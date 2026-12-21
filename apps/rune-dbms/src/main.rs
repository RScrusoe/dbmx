mod browse;
mod browse_presentation_host;
mod browse_refresh_host;
mod browse_retained;
mod browse_state_view;
#[cfg(test)]
mod cache_acceptance_tests;
mod cell_editor;
mod cell_editor_view;
mod cell_filter_actions;
mod cell_host;
mod cell_menu_host;
mod clipboard_pasteboard;
mod command_palette;
mod command_palette_view;
mod connection_import;
mod connections;
mod diagnostics;
mod diagnostics_dispatch;
mod diagnostics_host;
#[cfg(test)]
mod e2e_flows_a;
#[cfg(test)]
mod e2e_flows_b;
#[cfg(test)]
mod e2e_flows_c;
#[cfg(test)]
mod e2e_harness;
mod full_value_copy;
#[cfg(test)]
mod visual_qa_browse;
#[cfg(test)]
mod visual_qa_connections;
#[cfg(test)]
mod visual_qa_modals;
#[cfg(test)]
mod visual_qa_workspace;
#[rustfmt::skip]
mod diagnostics_view;
mod ai_context;
mod auto_refresh;
mod cheat_sheet;
mod complete_table_export;
mod complete_table_export_dispatch;
mod complete_table_export_host;
mod engine;
mod escape_routing;
mod explain_learning;
mod export_host;
mod filter_editor;
mod filter_editor_view;
mod filter_host;
#[cfg(test)]
#[allow(unused_mut)]
mod inspector_acceptance_tests;
mod inspector_dispatch;
#[cfg(test)]
mod interaction_audit;
mod keybind_catalog;
mod local_page_sort;
mod navigation_host;
mod overview;
mod palette_highlight;
mod popup_guard;
mod profile_actions_host;
mod profile_editor;
mod profile_form;
#[allow(dead_code)]
mod query;
mod query_history;
mod query_statement;
mod row_count_host;
mod row_delete_host;
mod scratchpad;
mod scratchpad_view;
#[allow(dead_code)]
mod settings;
mod settings_save_host;
#[cfg(test)]
mod settings_shutdown_tests;
#[allow(dead_code)]
mod settings_view;
mod snapshot_diff;
mod start_view;
mod startup_host;
mod startup_session;
#[allow(dead_code)]
mod status_bar;
mod table_sidebar_host;
mod table_sidebar_navigation;
mod tabs;
mod tabs_host;
mod tabs_runtime;
mod tabs_view;
#[cfg(test)]
mod test_alloc;
mod theme;
mod timestamp_controls_host;
mod timestamp_formatter;
mod timestamp_host;
mod toast_host;
mod usage_cleanup;
#[cfg(test)]
mod wide_frame_bench;
// The adapter exposes typed raw cells/identities for the next clipboard and inspector slices.
#[allow(dead_code)]
mod grid;

use my_dbms_ffi::{
    BrowsePageSize, ConnectionProfileRecord, ExplorerEngine, PrimaryKeyValueInput,
    ProfileAccessMode, RecentQuickConnectRecord, TableBrowseInput, TableBrowsePreferenceRecord,
    TableFilterInput, TableFilterOperator, TablePageRecord, TableSortDirection, TableSortInput,
};
#[cfg(any(debug_assertions, test))]
use my_dbms_ffi::{ColumnChunk, ColumnKind, ProfileEngine, ProfileTlsMode, TableColumnRecord};
use popup_guard::GuardedModal;
use rune::{
    col, el, icon, row, spacer, text, App, AppSpec, Cursor, Cx, Drag, El, FileDialogOptions,
    LiveRegion, Phase, TextEdit, TextStyle, Titlebar, Transition, Tx,
};
use rune_kit::{
    Badge, Button, ButtonVariant, Checkbox, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    Placement, Select, SelectAppearance, Sidebar, SidebarRow, SortDir, TableState, TextInput,
};
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, Eq, PartialEq)]
struct SelectedExportContext {
    tab: String,
    session: String,
    route: Route,
    profile: Option<String>,
    database: Option<String>,
    table: Option<String>,
}

impl SelectedExportContext {
    fn capture(state: &State) -> Self {
        Self {
            tab: tabs_host::active_tab_id(state),
            session: tabs_host::active_session_id(state),
            route: state.route,
            profile: state.profile.clone(),
            database: state.database.clone(),
            table: state.table.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DisplayedBrowseRequest {
    context: SelectedExportContext,
    input: TableBrowseInput,
}

/// Row-scoped presentation state for the inspector. Storing the owning row
/// identity lets a new selection start clean without a sweep of call sites.
#[derive(Default)]
struct InspectorPresentation {
    row_identity: Option<String>,
    raw_columns: std::collections::HashSet<String>,
    /// The field the roving group acts on, as a cell index, and the row that
    /// index belongs to. A new row starts at its first field.
    field: usize,
    field_row: Option<String>,
}

impl InspectorPresentation {
    /// The roving field for `row_identity`, resetting to the first field when
    /// the inspector moved to another row.
    fn field_for(&self, row_identity: &str) -> usize {
        if self.field_row.as_deref() == Some(row_identity) {
            self.field
        } else {
            0
        }
    }

    fn set_field(&mut self, row_identity: &str, field: usize) {
        self.field_row = Some(row_identity.to_owned());
        self.field = field;
    }
}

/// Last-known health of the active connection. Kept separate from the generic
/// `error`/`loading` flags so an unrelated copy, query, or export failure can
/// never misreport the connection as down — or an idle app as connected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Failed,
}

/// Bounded catalog cache. Sibling modules access these fields through the
/// familiar HashMap API, so the bound is enforced inside every write path
/// (`insert`, `entry().or_insert_with`) rather than at a handful of call sites.
const PALETTE_CATALOG_CAPACITY: usize = 24;

fn cache_palette_catalog<K: Clone + Eq + Hash>(
    entries: &mut HashMap<K, Vec<String>>,
    recency: &mut VecDeque<K>,
    key: K,
    value: Vec<String>,
) {
    recency.retain(|existing| existing != &key);
    entries.insert(key.clone(), value);
    recency.push_back(key);
    while entries.len() > PALETTE_CATALOG_CAPACITY {
        let Some(oldest) = recency.pop_front() else {
            break;
        };
        entries.remove(&oldest);
    }
}

#[derive(Debug)]
struct PaletteCatalogCache<K: Eq + Hash> {
    entries: HashMap<K, Vec<String>>,
    recency: VecDeque<K>,
    /// Advances on every content change so a consumer can key a memo on the
    /// catalog without hashing its (possibly thousands of) names.
    revision: u64,
}

impl<K: Eq + Hash> Default for PaletteCatalogCache<K> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            recency: VecDeque::new(),
            revision: 0,
        }
    }
}

impl<K: Eq + Hash + Clone> PaletteCatalogCache<K> {
    fn get<Q: ?Sized>(&self, key: &Q) -> Option<&Vec<String>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq,
    {
        self.entries.get(key)
    }

    fn contains_key<Q: ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq,
    {
        self.entries.contains_key(key)
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn insert(&mut self, key: K, value: Vec<String>) -> Option<Vec<String>> {
        self.revision = self.revision.wrapping_add(1);
        let previous = self.entries.remove(&key);
        cache_palette_catalog(&mut self.entries, &mut self.recency, key, value);
        previous
    }

    fn remove<Q: ?Sized>(&mut self, key: &Q) -> Option<Vec<String>>
    where
        K: Borrow<Q>,
        Q: Hash + Eq,
    {
        let removed = self.entries.remove(key);
        if removed.is_some() {
            self.revision = self.revision.wrapping_add(1);
            let entries = &self.entries;
            self.recency
                .retain(|existing| entries.contains_key::<K>(existing));
        }
        removed
    }

    #[cfg(test)]
    fn clear(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        self.revision = self.revision.wrapping_add(1);
        self.entries.clear();
        self.recency.clear();
    }

    fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&K, &mut Vec<String>) -> bool,
    {
        let mut removed = Vec::new();
        self.entries.retain(|key, value| {
            let retained = keep(key, value);
            if !retained {
                removed.push(key.clone());
            }
            retained
        });
        if !removed.is_empty() {
            self.revision = self.revision.wrapping_add(1);
        }
        self.recency
            .retain(|key| !removed.iter().any(|candidate| candidate == key));
    }

    fn entry(&mut self, key: K) -> PaletteCatalogEntry<'_, K> {
        PaletteCatalogEntry { cache: self, key }
    }

    fn touch(&mut self, key: &K) {
        if let Some(index) = self.recency.iter().position(|existing| existing == key) {
            if let Some(existing) = self.recency.remove(index) {
                self.recency.push_back(existing);
            }
        }
    }
}

struct PaletteCatalogEntry<'a, K: Eq + Hash + Clone> {
    cache: &'a mut PaletteCatalogCache<K>,
    key: K,
}

impl<'a, K: Eq + Hash + Clone> PaletteCatalogEntry<'a, K> {
    fn or_insert_with<F: FnOnce() -> Vec<String>>(self, default: F) -> &'a mut Vec<String> {
        let Self { cache, key } = self;
        if cache.entries.contains_key(&key) {
            cache.touch(&key);
        } else {
            cache.revision = cache.revision.wrapping_add(1);
            cache_palette_catalog(
                &mut cache.entries,
                &mut cache.recency,
                key.clone(),
                default(),
            );
        }
        cache
            .entries
            .get_mut(&key)
            .expect("catalog entry exists after or_insert_with")
    }
}

/// Where grid copies go. Tests install a memory clipboard on the runtime and
/// observe `Tx::copy`; the native app writes all representations to the OS
/// pasteboard directly so one item carries every form.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ClipboardMode {
    #[default]
    Memory,
    System,
}

/// Completion needs both a live engine and an app handle. A dropped request
/// must say so; the next Ctrl+Space arms a fresh retry.
const COMPLETION_UNAVAILABLE: &str = "Completion unavailable — database not ready";

#[derive(Default)]
struct State {
    route: Route,
    clipboard_mode: ClipboardMode,
    overview: overview::OverviewState,
    /// Explicit cross-database comparison sheet. Memory-only, user-opened.
    compare_open: bool,
    compare: overview::cross_tenant_compare::CompareState,
    compare_left_filter: TextEdit,
    compare_right_filter: TextEdit,
    cell_editor: Option<cell_editor_view::CellEditorModel>,
    cell_editor_session: u64,
    pending_cell_menu_read: Option<cell_menu_host::PendingRead>,
    /// A copy waiting on complete values for truncated cells.
    full_copy: Option<full_value_copy::Pending>,
    full_copy_generation: u64,
    /// Whether the browse actions menu (copy/export) is open.
    browse_actions_menu: bool,
    /// Whether the auto-refresh cadence menu is open.
    auto_refresh_menu_open: bool,
    row_delete_preview: Option<row_delete_host::PendingPreview>,
    row_delete_confirmation: Option<row_delete_host::Confirmation>,
    row_delete_pending_delete: Option<row_delete_host::PendingDelete>,
    engine: Option<Arc<ExplorerEngine>>,
    profiles: Vec<my_dbms_ffi::ConnectionProfileRecord>,
    /// Cached profile-id lookup for `recent_table_history.retain_profiles`.
    /// Validated against `profiles` each poll without allocating in steady state.
    recent_table_profile_ids: HashSet<String>,
    quick_connects: Vec<RecentQuickConnectRecord>,
    recent_table_history: table_sidebar_navigation::RecentContextHistory,
    recent_table_history_revision: u64,
    quick_connects_loaded: bool,
    quick_connect_error: Option<String>,
    quick_connect_pending: Option<RecentQuickConnectRecord>,
    quick_connect_generation: u64,
    pending_recent_visit: Option<(String, String, String)>,
    saved_session: Option<startup_session::SavedSession>,
    startup_generation: u64,
    tabs: Option<tabs::TabWorkspace>,
    /// A close waiting on the discard-draft confirmation.
    pending_tab_close: Option<tabs_host::PendingTabClose>,
    /// "Don't ask again" for the rest of this session.
    skip_tab_close_confirmation: bool,
    pending_history_navigation: Option<navigation_host::PendingHistoryNavigation>,
    pending_scratchpad_return: Option<navigation_host::PendingScratchpadReturn>,
    tabs_view: tabs_view::TabsViewState,
    tab_items: Vec<tabs_view::TabPresentation>,
    tab_sequence: u64,
    import_notice: Option<String>,
    import_busy: bool,
    databases: Vec<String>,
    recent_databases: Vec<String>,
    tables: Vec<String>,
    /// Advances whenever `tables` is replaced, so memoised presentations (the
    /// table sidebar) rebuild exactly when the catalog changes.
    tables_revision: u64,
    database_search: TextEdit,
    database_chooser_highlight: Option<String>,
    table_search: TextEdit,
    filter_value: TextEdit,
    filter_editor: filter_editor::FilterEditorModel,
    /// UI-only: the full filter editor is mounted only while this is true.
    /// Applied filters stay readable as chips in the collapsed bar.
    filter_editor_expanded: bool,
    filter_editor_key: Option<String>,
    grid_find_text: TextEdit,
    grid_find_visible: bool,
    filter_column: Option<String>,
    browse: browse::BrowseState,
    /// Durable sort load in flight for a freshly opened table. Fenced by context
    /// and generation so a late completion cannot reorder another table's page.
    pending_sort_preference: Option<browse::SortPreferenceLoad>,
    /// Request that produced the currently installed browse page. Filter drafts
    /// and newer in-flight requests must not change the SQL shown for this page.
    displayed_browse_request: Option<DisplayedBrowseRequest>,
    ui_sessions: browse::UiSessions,
    /// Decoded browse pages retained per tab+table, so returning to an
    /// unchanged tab restores its grid synchronously instead of refetching.
    browse_retained: browse_retained::RetainedBrowsePages,
    /// Data revision of the page currently installed in `grid`. Compared with
    /// the table's current revision when the page is retained.
    installed_page_revision: u64,
    profile: Option<String>,
    database: Option<String>,
    table: Option<String>,
    has_page: bool,
    grid_has_more: bool,
    grid: grid::GridState,
    query_grid: grid::GridState,
    query_find_text: TextEdit,
    query_find_visible: bool,
    /// Query generation the query find pill was armed for. Edits from an older
    /// generation must never filter a replacement result page.
    query_find_generation: u64,
    query_inspector: Option<query::query_view::QueryInspectorModel>,
    query_inspector_filter: TextEdit,
    query_tab_runtime: std::collections::HashMap<String, tabs_runtime::QueryTabRuntime>,
    query_model: query::query_view::QueryConsoleModel,
    /// Last poll's editor focus, used to drop a completion popup when focus
    /// leaves the SQL editor without consuming Escape.
    sql_completion_editor_focused: bool,
    /// Process-lifetime bounded ring of completed runs, keyed by profile+db.
    query_history: query_history::QueryHistory,
    query_history_open: bool,
    query_prepared: Option<grid::PreparedGridPage>,
    query_generation: u64,
    /// Page-local sort descriptor for the installed SQL result. Never a
    /// database sort: the SQL text owns the order returned by the engine.
    query_local_sort: Option<TableSortInput>,
    query_local_sort_generation: u64,
    query_context_key: Option<(String, String)>,
    query_editor_height: f32,
    query_plan_height: f32,
    settings: settings_view::SettingsViewState,
    settings_loaded: bool,
    timestamp_generation: u64,
    timestamp_overrides: timestamp_controls_host::Overrides,
    inspector: Option<grid::inspector::InspectorRow>,
    inspector_values: inspector_dispatch::HostState,
    inspector_presentation: InspectorPresentation,
    inspector_width: f32,
    inspector_filter: TextEdit,
    grid_key: Option<String>,
    status: String,
    /// Secondary line paired with the status; rendered only while its matching
    /// title is current so a stale detail can never outlive its confirmation.
    status_detail: Option<String>,
    /// One-shot status shown when the next page load finishes. Used by
    /// destructive writes so "Deleted N rows" is not overwritten by the
    /// refresh they trigger.
    pending_refresh_status: Option<String>,
    error: Option<String>,
    /// Error from a failed refresh of an already-installed page. Kept apart
    /// from `error` so unrelated UI failures never masquerade as a grid banner.
    retained_data_error: Option<String>,
    /// Footer status to restore once a retained-page error is dismissed.
    retained_page_status: Option<String>,
    loading: bool,
    /// Dedicated, last-known connection health. Only catalog/page lifecycle
    /// events change it; generic UI errors never do.
    connection_status: ConnectionStatus,
    connection_status_changed_at: Option<Duration>,
    /// Whether the landing was already on screen last poll. Focus enters the
    /// active connection only on the frame the landing appears.
    landing_was_shown: bool,
    /// Monotonic instant the current browse load started; drives the slow-load
    /// escape copy and button. Cleared when the load finishes or is stopped.
    table_load_started_at: Option<std::time::Duration>,
    /// Whole seconds the current load has run, projected once per poll for the
    /// loading pane so the view stays a pure function of state.
    table_load_elapsed_secs: u64,
    /// Monotonic instant the currently displayed page was installed.
    page_loaded_at: Option<std::time::Duration>,
    /// Precomputed relative freshness label for the browse footer.
    page_freshness_label: String,
    profile_select_open: bool,
    database_select_open: bool,
    database_dropdown_open: bool,
    filter_column_select_open: bool,
    page_size_select_open: bool,
    database_catalog_generation: u64,
    database_catalog_loading: bool,
    database_catalog_error: Option<String>,
    table_catalog_generation: u64,
    page_generation: u64,
    local_sort_generation: u64,
    profile_editor: Option<profile_editor::ProfileEditorState>,
    profile_editor_session_id: u64,
    profile_id_sequence: u64,
    profile_action_menu_profile_id: Option<String>,
    profile_action_menu_point: Option<[f32; 2]>,
    profile_action_status: profile_actions_host::Status,
    profile_action_generation: u64,
    profile_revisions: HashMap<String, u64>,
    profile_delete_generation: HashMap<String, u64>,
    profile_mutations: Arc<profile_actions_host::ProfileMutationCoordinator>,
    palette_open: bool,
    cheat_sheet_open: bool,
    pinned_tables: Vec<my_dbms_ffi::PinnedTableRecord>,
    saved_snippets: Vec<my_dbms_ffi::SavedSnippetRecord>,
    snippet_id_sequence: u64,
    color_tags: HashMap<String, String>,
    environment_labels: HashMap<String, String>,
    /// Folder name -> palette token, inherited by connections without their own tag.
    folder_colors: HashMap<String, String>,
    /// Folder whose inline color menu is open.
    folder_color_menu: Option<String>,
    /// Profile currently being dragged in the Connections sidebar.
    connection_drag_profile_id: Option<String>,
    /// Pointer during a connection drag, in window points, so the dragged row
    /// can follow it.
    connection_drag_point: Option<[f32; 2]>,
    /// Hovered drop target: `Some(None)` is the root/Connections group.
    connection_drop_target: Option<Option<String>>,
    /// Per-profile generation fencing folder-move completions.
    profile_move_generation: HashMap<String, u64>,
    palette_ui: command_palette_view::CommandPaletteViewState,
    palette_layer: command_palette::Layer,
    /// Prepared palette rows reused across keystrokes until an input changes.
    palette_candidates: navigation_host::PaletteCandidatesCache,
    palette_results: command_palette::RankedResults,
    palette_loading: bool,
    palette_error: Option<String>,
    palette_generation: u64,
    scratchpad: scratchpad::InvestigationScratchpad,
    scratchpad_ui: scratchpad_view::ScratchpadPanelState,
    scratchpad_open: bool,
    export_open: bool,
    /// True when the export panel was opened for every row in the current
    /// query result instead of the selected rows.
    export_all_rows: bool,
    selected_export_error: Option<String>,
    export_include_headers: bool,
    export_generation: u64,
    current_view_sql_generation: u64,
    palette_database_catalogs: PaletteCatalogCache<String>,
    palette_table_catalogs: PaletteCatalogCache<(String, String)>,
    diagnostics: diagnostics_host::HostState,
    browse_presentation: browse_presentation_host::BrowsePresentationHost,
    complete_table_export: complete_table_export_host::HostState,
    complete_table_export_ui: complete_table_export_dispatch::UiState,
    row_count: row_count_host::HostState,
    browse_refresh: browse_refresh_host::HostState,
    /// Footer overflow menu open (compact window only).
    browse_footer_overflow_open: bool,
    /// Generation of the in-flight auto-refresh page request, so only that
    /// request's failure can raise a supplementary toast. Stale completions
    /// clear it even when they are fenced out by a context change.
    auto_refresh_pending: Option<u64>,
    table_sidebar: table_sidebar_host::HostState,
    sidebar_bypass_target: Option<(String, String, String)>,
    table_sidebar_highlight: Option<String>,
    sidebar_width: f32,
    cell_editor_width: f32,
    cell_editor_height: f32,
    cell_editor_resize_start: Option<(f32, f32)>,
    /// Bounded, process-lifetime toast stack. Supplementary to the footer status.
    toasts: toast_host::Host,
    /// Monotonic instant the window was hidden, while it stays hidden:
    /// background polls and toast deadlines pause until it shows again.
    window_hidden_since: Option<Duration>,
    /// Monotonic write counter per durable browse preference. Process-lifetime
    /// only; fences read-modify-write saves against a concurrent forget.
    browse_preference_revisions: HashMap<(String, String, String), u64>,
    /// Once-per-launch idle usage-retention pass (no durable state).
    usage_cleanup: usage_cleanup::UsageCleanupScheduler,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Route {
    #[default]
    Browse,
    Sql,
    Overview,
    Settings,
    Diagnostics,
}

impl Default for command_palette::Layer {
    fn default() -> Self {
        Self::Default
    }
}

impl Default for command_palette::RankedResults {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            is_truncated: false,
        }
    }
}

impl profile_editor::ProfileEditorHost for State {
    fn profile_editor(&self) -> &profile_editor::ProfileEditorState {
        self.profile_editor
            .as_ref()
            .expect("profile editor callbacks only exist while the editor is mounted")
    }

    fn profile_editor_mut(&mut self) -> &mut profile_editor::ProfileEditorState {
        self.profile_editor
            .as_mut()
            .expect("profile editor callbacks only exist while the editor is mounted")
    }

    fn new_profile_id(&mut self) -> String {
        self.profile_id_sequence = self.profile_id_sequence.wrapping_add(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        format!("rune-profile-{nanos}-{}", self.profile_id_sequence)
    }

    fn dismiss_profile_editor(&mut self) {
        self.profile_editor = None;
        next_generation(&mut self.profile_editor_session_id);
    }

    fn dispatch_profile_editor_action(
        &mut self,
        action: profile_editor::ProfileEditorAction,
        input: Option<my_dbms_ffi::ConnectionProfileInput>,
        generation: u64,
        _tx: &mut Tx,
    ) {
        if action == profile_editor::ProfileEditorAction::Cancel {
            self.profile_editor = None;
            next_generation(&mut self.profile_editor_session_id);
            return;
        }
        let Some(input) = input else {
            return;
        };
        let session_id = self.profile_editor_session_id;
        let Some(engine) = self.engine.clone() else {
            if let Some(editor) = self.profile_editor.as_mut() {
                editor.finish(generation, Err("Engine unavailable".into()));
            }
            return;
        };
        let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
        let Some(handle) = handle else {
            if let Some(editor) = self.profile_editor.as_mut() {
                editor.finish(generation, Err("Engine unavailable".into()));
            }
            return;
        };
        let mutation = if action == profile_editor::ProfileEditorAction::Save {
            Some((
                input.id.clone(),
                self.profile_mutations.enqueue(input.id.clone()),
            ))
        } else {
            None
        };
        let color_tag = if action == profile_editor::ProfileEditorAction::Save {
            self.profile_editor
                .as_ref()
                .and_then(|editor| editor.color_tag().map(str::to_owned))
        } else {
            None
        };
        let environment_token = if action == profile_editor::ProfileEditorAction::Save {
            self.profile_editor
                .as_ref()
                .and_then(|editor| editor.environment_token().map(str::to_owned))
        } else {
            None
        };
        let mutation_generation = mutation
            .as_ref()
            .map(|(id, ticket)| (id.clone(), ticket.id()));
        std::thread::spawn(move || {
            let tag_engine = engine.clone();
            let api = engine::FfiProfileEditorApi::new(engine);
            let mut applied_tag = None;
            let mut applied_environment = None;
            let save_or_test = || {
                let result = engine::profile_editor_action(&api, action, input);
                if let Ok(engine::ProfileEditorResult::Saved(saved)) = &result {
                    let tag_saved = match color_tag.as_deref() {
                        Some(color) => tag_engine
                            .set_color_tag(saved.id.clone(), color.to_owned())
                            .is_ok(),
                        None => tag_engine.remove_color_tag(saved.id.clone()).is_ok(),
                    };
                    applied_tag = tag_saved.then(|| (saved.id.clone(), color_tag));
                    let label_saved = match environment_token.as_deref() {
                        Some(token) => tag_engine
                            .set_environment_label(saved.id.clone(), token.to_owned())
                            .is_ok(),
                        None => tag_engine
                            .remove_environment_label(saved.id.clone())
                            .is_ok(),
                    };
                    applied_environment =
                        label_saved.then(|| (saved.id.clone(), environment_token));
                }
                result
            };
            let result = match mutation {
                Some((_, ticket)) => ticket.run_result(save_or_test),
                None => save_or_test(),
            };
            handle.update(move |state, _| {
                if mutation_generation.as_ref().is_some_and(|(id, mutation)| {
                    result.is_ok()
                        && state.profile_mutations.latest_successful(id) != Some(*mutation)
                }) {
                    return;
                }
                if let Some((id, label)) = applied_environment {
                    match label {
                        Some(label) => {
                            state.environment_labels.insert(id, label);
                        }
                        None => {
                            state.environment_labels.remove(&id);
                        }
                    }
                }
                if let Some((id, tag)) = applied_tag {
                    match tag {
                        Some(color) => {
                            state.color_tags.insert(id, color);
                        }
                        None => {
                            state.color_tags.remove(&id);
                        }
                    }
                }
                complete_profile_editor_action(
                    state,
                    session_id,
                    generation,
                    action,
                    mutation_generation,
                    result,
                );
            });
        });
    }
}

impl grid::GridStateAccess for State {
    fn can_delete_rows(&self) -> bool {
        if self.route == Route::Sql {
            return false;
        }
        let count = self.grid_state().selected_row_indices().len().max(1);
        row_delete_host::menu_label(
            row_delete_host::access_mode(self),
            self.grid_state().has_primary_key(),
            count,
        )
        .is_some()
    }

    fn grid_state(&self) -> &grid::GridState {
        if self.route == Route::Sql {
            &self.query_grid
        } else {
            &self.grid
        }
    }

    fn grid_state_mut(&mut self) -> &mut grid::GridState {
        if self.route == Route::Sql {
            &mut self.query_grid
        } else {
            &mut self.grid
        }
    }

    fn related_table_for(
        &self,
        target: &grid::cell_menu::CellTarget,
    ) -> Option<grid::cell_menu::RelatedTable> {
        cell_menu_host::related_table_for(self, target)
    }
}

impl row_count_host::Host for State {
    fn row_count_host(&self) -> &row_count_host::HostState {
        &self.row_count
    }
    fn row_count_host_mut(&mut self) -> &mut row_count_host::HostState {
        &mut self.row_count
    }
    fn request_exact_row_count(&mut self, _tx: &mut Tx) {
        browse_refresh_host::dispatch_count(self, true);
    }
}

impl status_bar::Host for State {
    fn show_filters(&mut self, _tx: &mut Tx) {
        self.filter_value.focused = true;
    }

    fn request_exact_count(&mut self, _tx: &mut Tx) {
        browse_refresh_host::dispatch_count(self, true);
    }

    fn diagnostics_label(&self) -> Option<&'static str> {
        Some(match self.diagnostics.model.state {
            diagnostics::CaptureState::Off => "Diagnostics",
            diagnostics::CaptureState::Capturing => "Capturing",
            diagnostics::CaptureState::Paused => "Capture paused",
        })
    }

    fn show_diagnostics(&mut self, tx: &mut Tx) {
        open_diagnostics(self, tx);
    }
}

impl query::query_view::QueryConsoleHost for State {
    fn query_model(&self) -> &query::query_view::QueryConsoleModel {
        &self.query_model
    }
    fn query_model_mut(&mut self) -> &mut query::query_view::QueryConsoleModel {
        &mut self.query_model
    }
    fn query_context(&self) -> Option<query::QueryContext> {
        let profile = self
            .profiles
            .iter()
            .find(|p| Some(p.id.as_str()) == self.profile.as_deref())?;
        Some(query::QueryContext {
            profile_id: profile.id.clone(),
            database: self.database.clone()?,
            access_mode: profile.access_mode,
        })
    }
    fn dispatch_query(&mut self, request: query::QueryExecutionRequest) {
        // The controller picks redacted error copy from the active profile's
        // engine when the worker result is accepted. Every query run funnels
        // through here before that result arrives, so record the engine on the
        // profile backing this request (covers browse-initiated and restored
        // SQL tabs alike).
        if let Some(profile) = self.profiles.iter().find(|p| p.id == request.profile_id) {
            self.query_model.controller.set_engine(profile.engine);
        }
        let Some(engine) = self.engine.clone() else {
            settle_unstarted_query(self, "the database engine is unavailable.");
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            settle_unstarted_query(self, "the application is not ready.");
            return;
        };
        let context_key = (request.profile_id.clone(), request.database.clone());
        let tab_id = self
            .tabs
            .as_ref()
            .map(|tabs| tabs.active().id.clone())
            .unwrap_or_default();
        let host_generation = next_generation(&mut self.query_generation);
        clear_query_sort(self);
        self.query_context_key = Some(context_key.clone());
        let generation = request.generation;
        let timestamp_mode = self.settings.settings.default_timestamp_mode;
        let timestamp_now = timestamp_host::now_unix_seconds();
        std::thread::spawn(move || {
            let api = query::FfiQueryApi::new(&engine);
            let result = query::execute_request_guarded(&api, &request);
            let (result, prepared) = match result {
                Ok(Some(result)) => {
                    let (result, prepared) = prepare_dispatched_query_result(
                        &request,
                        result,
                        timestamp_mode,
                        timestamp_now,
                    );
                    (result.map(Some), prepared)
                }
                other => (other, None),
            };
            handle.update(move |state, tx| {
                let applied = query::catch_worker_panic(|| {
                    if !query_completion_is_current_or_partial(
                        state,
                        &context_key,
                        &tab_id,
                        host_generation,
                        generation,
                        &result,
                    ) {
                        return;
                    }
                    let finished = match result {
                        Ok(Some(result)) => {
                            state.query_prepared = prepared;
                            query_completed_guarded(state, generation, Ok(result))
                        }
                        Ok(None) => false,
                        Err(error) => query_completed_guarded(state, generation, Err(error)),
                    };
                    if finished {
                        query::query_view::announce_query_outcome(state, tx);
                    }
                });
                if applied.is_err() {
                    settle_query_worker_panic(state);
                }
            });
        });
    }
    fn dispatch_explain(&mut self, request: query::ExplainExecutionRequest) {
        if let Some(profile) = self.profiles.iter().find(|p| p.id == request.profile_id) {
            self.query_model.controller.set_engine(profile.engine);
        }
        if self.query_model.controller.take_load_more_settled() {
            self.query_model.load_more_in_flight = false;
        }
        if self
            .query_model
            .controller
            .take_explain_invalidation()
            .is_some_and(|invalidation| invalidation.had_result)
        {
            clear_query_grid_state(self);
        }
        let generation = request.generation;
        let Some(engine) = self.engine.clone() else {
            self.query_model
                .controller
                .settle_unstarted_explain("The explain plan could not be started.");
            self.query_model.message = "Query plan could not be started.".into();
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            self.query_model
                .controller
                .settle_unstarted_explain("The explain plan could not be started.");
            self.query_model.message = "Query plan could not be started.".into();
            return;
        };
        std::thread::spawn(move || {
            let api = query::FfiQueryApi::new(&engine);
            let result = query::execute_explain_request_guarded(&api, &request);
            let plan = match result {
                Ok(Some(plan)) => Ok(plan),
                Ok(None) => return,
                Err(error) => Err(error),
            };
            handle.update(move |state, _| {
                let applied = query::catch_worker_panic(|| {
                    query::query_view::explain_completed(state, generation, plan);
                });
                if applied.is_err() {
                    settle_query_worker_panic(state);
                }
            });
        });
    }
    fn open_sql_in_new_console_tab(&mut self, sql: String) {
        tabs_host::open_sql_console_with_sql(self, sql);
    }
    fn open_query_export(&mut self, all_rows: bool) {
        self.export_open = true;
        self.export_all_rows = all_rows;
        self.export_include_headers = true;
        self.selected_export_error = None;
    }
    fn dispatch_stop_server_query(&mut self, profile_id: String, generation: u64) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            return;
        };
        std::thread::spawn(move || {
            let result = engine.cancel_mysql_query_for_run(profile_id.clone(), generation);
            handle.update(move |state, _| {
                query::query_view::server_cancel_completed(state, generation, profile_id, result);
            });
        });
    }
    fn stop_query_worker(&mut self, _generation: u64) { /* the FFI call is synchronous; token drops later work */
    }
    fn record_query_history(&mut self, entry: query_history::HistoryEntry) {
        self.query_history.record(entry);
    }
    fn query_history(&self) -> Option<&query_history::QueryHistory> {
        Some(&self.query_history)
    }
    fn query_history_open(&self) -> bool {
        self.query_history_open
    }
    fn set_query_history_open(&mut self, open: bool) {
        self.query_history_open = open;
    }
    fn save_snippet(&mut self, draft: query_history::SnippetDraft) -> Result<(), String> {
        if let Some(error) = draft.validation_error() {
            return Err(error.to_owned());
        }
        let Some(engine) = self.engine.clone() else {
            return Err("Application state is not ready.".to_owned());
        };
        self.snippet_id_sequence = self.snippet_id_sequence.wrapping_add(1);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let id = format!("rune-snippet-{nanos}-{}", self.snippet_id_sequence);
        engine
            .save_snippet(id, draft.name, draft.sql)
            .map_err(|_| "Could not save the snippet.".to_owned())?;
        self.saved_snippets = engine.saved_snippets().unwrap_or_default();
        Ok(())
    }
    fn install_query_page(&mut self, _page: TablePageRecord) {
        if let Some(prepared) = self.query_prepared.take() {
            clear_query_sort(self);
            self.query_grid.install_page(prepared);
            self.query_model.result_rows = self.query_grid.row_count();
        }
        // A continuation refreshes rows in the same result; the user's find
        // session belongs to that result and must survive the new page. The
        // dispatch bumps the host generation, so re-arm the find fence too.
        if !self.query_model.installing_continuation_page {
            close_query_find(self, None);
        } else if self.query_find_visible {
            self.query_find_generation = self.query_generation;
        }
        self.query_inspector = None;
        self.query_inspector_filter = TextEdit::default();
    }

    fn clear_query_result(&mut self) {
        clear_query_grid_state(self);
        close_query_find(self, None);
    }

    fn dismiss_completion(&mut self) {
        query::query_completion::dismiss_completion(self);
    }

    fn route_editor_escape(&mut self, tx: &mut Tx) -> bool {
        route_escape_with_focus(self, tx)
    }
}

impl query::query_view::QueryInspectorHost for State {
    fn query_inspector(&self) -> Option<&query::query_view::QueryInspectorModel> {
        self.query_inspector.as_ref()
    }
    fn query_inspector_mut(&mut self) -> &mut Option<query::query_view::QueryInspectorModel> {
        // query_view replaces or clears the model through this single seam
        // (open, step, close). A column filter belongs to one inspected row,
        // so it must not survive onto the next model.
        self.query_inspector_filter = TextEdit::default();
        &mut self.query_inspector
    }
    fn query_inspector_filter(&self) -> &TextEdit {
        &self.query_inspector_filter
    }
    fn query_inspector_filter_mut(&mut self) -> &mut TextEdit {
        &mut self.query_inspector_filter
    }
    fn query_inspector_grid(&self) -> &grid::GridState {
        &self.query_grid
    }
}

impl query::query_completion::CompletionHost for State {
    fn completion_state(&self) -> &query::query_completion::CompletionState {
        &self.query_model.completion
    }
    fn completion_state_mut(&mut self) -> &mut query::query_completion::CompletionState {
        &mut self.query_model.completion
    }
    fn completion_snapshot(&self) -> Option<query::query_completion::CompletionSnapshot> {
        use query::query_view::QueryConsoleHost;
        Some(query::query_completion::CompletionSnapshot {
            context: self.query_context()?,
            tab_id: self.tabs.as_ref()?.active().id.clone(),
            sql: std::rc::Rc::from(self.query_model.editor.text.as_str()),
            caret_utf8: self
                .query_model
                .editor
                .focus
                .min(self.query_model.editor.text.len()),
            anchor_utf8: self
                .query_model
                .editor
                .anchor
                .min(self.query_model.editor.text.len()),
            active_table: self.table.clone(),
            revision: self.query_model.editor_revision(),
        })
    }
    fn dispatch_completion(&mut self, request: query::QueryCompletionRequest) {
        let Some(engine) = self.engine.clone() else {
            self.query_model.message = COMPLETION_UNAVAILABLE.into();
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            self.query_model.message = COMPLETION_UNAVAILABLE.into();
            return;
        };
        std::thread::spawn(move || {
            let api = query::FfiQueryApi::new(&engine);
            let result = query::query_completion::run_worker_guarded(&api, &request);
            handle.update(move |state, _| {
                let applied = query::catch_worker_panic(|| {
                    query::query_completion::completion_completed(state, request, result);
                });
                if applied.is_err() {
                    state.query_model.message = query::worker_panic_message().into();
                }
            });
        });
    }
}

impl settings_view::SettingsHost for State {
    fn settings_state(&self) -> &settings_view::SettingsViewState {
        &self.settings
    }
    fn settings_state_mut(&mut self) -> &mut settings_view::SettingsViewState {
        &mut self.settings
    }
    fn retry_settings_load(&mut self) {
        self.settings_loaded = false;
        settings_view::request_load(self);
    }
    fn accent_changed(&mut self, intent: settings_view::AccentChangeIntent) {
        #[cfg(target_os = "macos")]
        settings_view::appearance::enqueue_native_accent(match intent {
            settings_view::AccentChangeIntent::Set(hex) => hex,
            settings_view::AccentChangeIntent::Reset => String::new(),
        });
        #[cfg(not(target_os = "macos"))]
        let _ = intent;
    }
    fn dispatch_settings(&mut self, action: settings_view::SettingsAction) {
        let Some(engine) = self.engine.clone() else {
            match action {
                settings_view::SettingsAction::Load { .. } => self.settings.fail_load_unavailable(),
                settings_view::SettingsAction::Save { .. } => {}
            }
            return;
        };
        let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
            match action {
                settings_view::SettingsAction::Load { .. } => self.settings.fail_load_unavailable(),
                settings_view::SettingsAction::Save { .. } => {}
            }
            return;
        };
        match action {
            settings_view::SettingsAction::Load { generation } => {
                std::thread::spawn(move || {
                    let store = engine::FfiSettingsStore::new(engine.clone());
                    let result = settings::load_settings(&store)
                        .map_err(|_| "Settings are unavailable.".to_owned());
                    let succeeded = result.is_ok();
                    let refresh_handle = handle.clone();
                    handle.update(move |state, _| {
                        let accepted = state.settings.accept_load(generation, result);
                        if accepted && succeeded {
                            state.settings_loaded = true;
                            install_settings_shutdown(state, engine);
                        } else if accepted {
                            // A failed load leaves the default draft on screen. Keep
                            // autosave and every save path disarmed until a retry.
                            state.settings_loaded = false;
                        }
                        if accepted {
                            queue_timestamp_reformat(state, refresh_handle);
                        }
                    });
                });
            }
            settings_view::SettingsAction::Save {
                generation,
                settings,
            } => {
                install_settings_shutdown(self, engine.clone());
                settings_save_host::schedule(move || {
                    let result = persist_settings(engine, &settings);
                    let save_succeeded = result.is_ok();
                    let refresh_handle = handle.clone();
                    handle.update(move |state, _| {
                        state.settings.accept_save(generation, result);
                        if save_succeeded {
                            queue_timestamp_reformat(state, refresh_handle);
                        }
                    });
                });
            }
        }
    }
}

fn persist_settings(
    engine: Arc<ExplorerEngine>,
    settings: &settings::AppSettings,
) -> Result<(), String> {
    let store = engine::FfiSettingsStore::new(engine);
    engine::save_settings(&store, settings).and_then(|()| {
        settings::save_timestamp_mode(&store, settings.default_timestamp_mode)
            .map_err(|_| "Timestamp display could not be saved.".to_owned())?;
        settings::save_theme_mode(&store, settings.theme_mode)
            .map_err(|_| "Appearance preference could not be saved.".to_owned())
    })
}

fn install_settings_shutdown(state: &mut State, engine: Arc<ExplorerEngine>) {
    state.settings.install_shutdown_save(move |snapshot| {
        settings_save_host::schedule(move || {
            if persist_settings(engine, &snapshot).is_err() {
                eprintln!("MyDBMS: final Settings save failed.");
            }
        });
    });
}

fn next_generation(generation: &mut u64) -> u64 {
    *generation = generation.wrapping_add(1);
    *generation
}

impl State {
    fn set_connection_status(&mut self, status: ConnectionStatus) {
        self.connection_status = status;
        self.connection_status_changed_at = Some(browse_refresh_host::monotonic_now());
    }

    /// Replaces the table catalog and advances its revision, so memoised
    /// presentations rebuild exactly when the catalog changes.
    pub(crate) fn install_tables(&mut self, tables: Vec<String>) {
        self.tables = tables;
        self.tables_revision = self.tables_revision.wrapping_add(1);
    }
}

/// The engine surfaces `ExplorerError::Connection` as this fixed, redacted
/// string. A browse failure with any other cause must not mark the connection
/// down, mirroring Swift's `ExplorerClientError.connection` check.
fn is_connection_failure(message: &str) -> bool {
    message == "database connection failed"
}

/// Seconds a table load must stay in flight before the loading pane offers the
/// "stop and load without filters" escape hatch.
const SLOW_LOAD_ESCAPE_SECS: u64 = 3;

/// Point after which a retained page's freshness switches from "just now" to a
/// relative age, and the cadence used to refresh that relative label.
const FRESHNESS_JUST_NOW_SECS: u64 = 10;
const FRESHNESS_RELATIVE_STEP_SECS: u64 = 60;

/// Fixed copy for a failed export write. Deliberately omits the underlying
/// `io::Error` so an absolute path or server detail can never reach the UI.
const EXPORT_WRITE_FAILURE_MESSAGE: &str =
    "Could not write export file. The selected rows could not be exported.";
const CURRENT_VIEW_SQL_COPY_TITLE: &str = "Current-view SQL copied";
const CURRENT_VIEW_SQL_COPY_DETAIL: &str =
    "Copied the SQL for the current table view to the clipboard.";

/// Supplementary toast for a selected-rows export that finished away from the
/// user's attention. The footer status set beside it remains the source of truth.
fn toast_export_succeeded(state: &mut State) {
    state.toasts.push(
        export_success_status(state, "exported"),
        None,
        browse_refresh_host::monotonic_now(),
    );
}

fn toast_export_failed(state: &mut State) {
    state.toasts.push(
        "Export failed",
        Some(EXPORT_WRITE_FAILURE_MESSAGE.to_owned()),
        browse_refresh_host::monotonic_now(),
    );
}

/// Supplementary copy-done feedback. The inline footer status remains the
/// source of truth; toasts are the short-lived bounded notification layer.
fn toast_copy_done(state: &mut State, title: &'static str) {
    state
        .toasts
        .push(title, None, browse_refresh_host::monotonic_now());
}

/// Background auto-refresh failed while a retained page stayed installed.
fn toast_refresh_failed(state: &mut State) {
    state.toasts.push(
        "Refresh failed",
        Some("The retained table data was not changed.".to_owned()),
        browse_refresh_host::monotonic_now(),
    );
}

/// Cmd/Ctrl-Shift-' — the N15 keybinding. `key_base` also catches the shifted
/// quote an OS layout may deliver instead of the apostrophe.
fn toast_focus_chord(event: &rune::KeyEvent) -> bool {
    event.mods.cmd
        && event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && (event.is_command('\'') || matches!(&event.key, rune::Key::Command(c) if *c == '"'))
}

/// Cmd/Ctrl-Shift-E — request the exact filtered row count. The text form
/// covers OS layouts that deliver a shifted letter as text instead of a command.
fn exact_count_chord(event: &rune::KeyEvent) -> bool {
    event.mods.cmd
        && event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && (event.is_command('e')
            || matches!(&event.key, rune::Key::Text(key) if key.eq_ignore_ascii_case("e")))
}

/// Cmd/Ctrl-Shift-O opens the database chooser from anywhere.
fn database_chooser_chord(event: &rune::KeyEvent) -> bool {
    event.mods.cmd
        && event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && (event.is_command('o')
            || matches!(&event.key, rune::Key::Text(key) if key.eq_ignore_ascii_case("o")))
}

fn freshness_label_for(age: Duration) -> String {
    let secs = age.as_secs();
    if secs < FRESHNESS_JUST_NOW_SECS {
        "Updated just now".to_owned()
    } else if secs < FRESHNESS_RELATIVE_STEP_SECS {
        "Updated 1m ago".to_owned()
    } else {
        format!("Updated {}m ago", secs / FRESHNESS_RELATIVE_STEP_SECS)
    }
}

/// Delay until the displayed freshness label next changes, so an idle window
/// only wakes on a real transition instead of drawing every frame.
fn freshness_wake_after(age: Duration) -> Duration {
    let secs = age.as_secs();
    let remaining = if secs < FRESHNESS_JUST_NOW_SECS {
        FRESHNESS_JUST_NOW_SECS as f64 - age.as_secs_f64()
    } else {
        FRESHNESS_RELATIVE_STEP_SECS as f64
            - (age.as_secs_f64() % FRESHNESS_RELATIVE_STEP_SECS as f64)
    };
    Duration::from_secs_f64(remaining.max(0.5))
}

enum TimestampGridTarget {
    Browse,
    Query,
    RetainedQueryTab(String),
}

/// Rebuild timestamp display projections off the UI thread after preferences
/// load or save. Each result is fenced by generation and stable table key, so
/// raw page snapshots and active tab state remain untouched.
fn queue_timestamp_reformat(state: &mut State, handle: rune::AppHandle<State>) {
    let generation = next_generation(&mut state.timestamp_generation);
    let mode = state.settings.settings.default_timestamp_mode;
    let now = timestamp_host::now_unix_seconds();
    let identity = timestamp_identity(state);
    let browse_modes = timestamp_controls_host::column_modes(
        &state.grid.column_metadata(),
        identity.as_ref(),
        &state.timestamp_overrides,
        mode,
    );
    let browse_columns = state.grid.column_metadata();
    let browse_tab_id = state.tabs.as_ref().map(|tabs| tabs.active().id.clone());
    let browse_page_generation = state.page_generation;
    let query_identity = query_timestamp_identity(state);
    let query_modes = timestamp_controls_host::column_modes(
        &state.query_grid.column_metadata(),
        query_identity.as_ref(),
        &state.timestamp_overrides,
        mode,
    );
    let mut snapshots = vec![
        (
            TimestampGridTarget::Browse,
            state.grid.timestamp_source_snapshot(),
            browse_modes,
            browse_columns,
        ),
        (
            TimestampGridTarget::Query,
            state.query_grid.timestamp_source_snapshot(),
            query_modes,
            state.query_grid.column_metadata(),
        ),
    ];
    snapshots.extend(state.query_tab_runtime.iter().map(|(id, runtime)| {
        let modes = retained_query_tab_timestamp_modes(state, id, &runtime.grid, mode);
        (
            TimestampGridTarget::RetainedQueryTab(id.clone()),
            runtime.grid.timestamp_source_snapshot(),
            modes,
            runtime.grid.column_metadata(),
        )
    }));
    std::thread::spawn(move || {
        let projections = snapshots
            .into_iter()
            .map(|(target, source, modes, columns)| {
                let table_key = source.table_key.clone();
                let values =
                    timestamp_host::format_grid_snapshot_with_column_modes(&source, &modes, now);
                (target, table_key, columns, values)
            })
            .collect::<Vec<_>>();
        handle.update(move |state, _| {
            if state.timestamp_generation != generation {
                return;
            }
            for (target, table_key, columns, values) in projections {
                let target_is_current = match &target {
                    TimestampGridTarget::Browse => {
                        timestamp_controls_host::browse_projection_is_current(
                            browse_tab_id.as_deref(),
                            state.tabs.as_ref().map(|tabs| tabs.active().id.as_str()),
                            browse_page_generation,
                            state.page_generation,
                            &columns,
                            &state.grid.column_metadata(),
                        )
                    }
                    TimestampGridTarget::Query => state.query_grid.column_metadata() == columns,
                    TimestampGridTarget::RetainedQueryTab(id) => state
                        .query_tab_runtime
                        .get(id)
                        .is_some_and(|runtime| runtime.grid.column_metadata() == columns),
                };
                if !target_is_current {
                    continue;
                }
                let grid = match target {
                    TimestampGridTarget::Browse => Some(&mut state.grid),
                    TimestampGridTarget::Query => Some(&mut state.query_grid),
                    TimestampGridTarget::RetainedQueryTab(id) => state
                        .query_tab_runtime
                        .get_mut(&id)
                        .map(|runtime| &mut runtime.grid),
                };
                if let Some(grid) = grid {
                    grid.install_timestamp_projection(&table_key, values);
                }
            }
            if let Some(row) = state
                .inspector
                .as_ref()
                .map(|inspector| inspector.row_index)
            {
                state.inspector = grid::inspector::inspect_row(&state.grid, row);
            }
        });
    });
}

fn timestamp_identity(state: &State) -> Option<timestamp_controls_host::TableIdentity> {
    Some(timestamp_controls_host::TableIdentity {
        profile_id: state.profile.clone()?,
        database: state.database.clone()?,
        table: state.table.clone()?,
    })
}

fn header_timestamp_options(state: &State, column: &str) -> Option<grid::HeaderTimestampOptions> {
    let identity = timestamp_identity(state)?;
    let tab_id = state.tabs.as_ref()?.active().id.clone();
    let schema_generation = state.grid.schema_generation()?;
    let metadata = state
        .grid
        .column_metadata()
        .into_iter()
        .find(|metadata| metadata.name == column)?;
    if !timestamp_host::is_timestamp_type(&metadata.data_type) {
        return None;
    }
    let override_mode = state
        .timestamp_overrides
        .get(&timestamp_controls_host::key(&identity, column))
        .copied();
    Some(grid::HeaderTimestampOptions {
        mode: override_mode.unwrap_or(state.settings.settings.default_timestamp_mode),
        use_global_default: override_mode.is_none(),
        context: grid::HeaderTimestampContext {
            profile_id: identity.profile_id,
            database: identity.database,
            table: identity.table,
            tab_id,
            page_generation: state.page_generation,
            schema_generation,
        },
    })
}

fn header_timestamp_action(
    state: &mut State,
    column: &str,
    context: &grid::HeaderTimestampContext,
    action: grid::HeaderTimestampAction,
    _tx: &mut Tx,
) {
    let current_identity = timestamp_identity(state);
    let context_identity = timestamp_controls_host::TableIdentity {
        profile_id: context.profile_id.clone(),
        database: context.database.clone(),
        table: context.table.clone(),
    };
    let current_column = state
        .grid
        .column_metadata()
        .into_iter()
        .find(|metadata| metadata.name == column);
    if current_identity.as_ref() != Some(&context_identity)
        || state.tabs.as_ref().map(|tabs| tabs.active().id.as_str())
            != Some(context.tab_id.as_str())
        || state.page_generation != context.page_generation
        || state.grid.schema_generation() != Some(context.schema_generation)
        || !current_column
            .is_some_and(|metadata| timestamp_host::is_timestamp_type(&metadata.data_type))
    {
        return;
    }
    let mode = match action {
        grid::HeaderTimestampAction::Raw => Some(settings::TimestampDisplayMode::Raw),
        grid::HeaderTimestampAction::Local => Some(settings::TimestampDisplayMode::Local),
        grid::HeaderTimestampAction::Utc => Some(settings::TimestampDisplayMode::Utc),
        grid::HeaderTimestampAction::Relative => Some(settings::TimestampDisplayMode::Relative),
        grid::HeaderTimestampAction::UseGlobalDefault => None,
    };
    timestamp_controls_host::set(
        &mut state.timestamp_overrides,
        &context_identity,
        column,
        mode,
    );
    if let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone())) {
        queue_timestamp_reformat(state, handle);
    }
}

fn query_timestamp_identity(state: &State) -> Option<timestamp_controls_host::TableIdentity> {
    let context = query::query_view::QueryConsoleHost::query_context(state)?;
    Some(timestamp_controls_host::TableIdentity {
        profile_id: context.profile_id,
        database: context.database,
        table: String::new(),
    })
}

/// A retained SQL tab's overrides are keyed by the profile/database captured on
/// that tab, never by the active connection. This keeps an override on one tab
/// from appearing on a different tab that happens to share a column name.
fn retained_query_tab_timestamp_modes(
    state: &State,
    tab_id: &str,
    grid: &grid::GridState,
    mode: settings::TimestampDisplayMode,
) -> Vec<settings::TimestampDisplayMode> {
    let identity = state
        .tabs
        .as_ref()
        .and_then(|tabs| tabs.tabs().iter().find(|tab| tab.id == tab_id))
        .and_then(|tab| {
            Some(timestamp_controls_host::TableIdentity {
                profile_id: tab.identity.profile_id.clone()?,
                database: tab.identity.database.clone()?,
                table: String::new(),
            })
        });
    timestamp_controls_host::column_modes(
        &grid.column_metadata(),
        identity.as_ref(),
        &state.timestamp_overrides,
        mode,
    )
}

fn query_header_timestamp_options(
    state: &State,
    column: &str,
) -> Option<grid::HeaderTimestampOptions> {
    if state.route != Route::Sql {
        return None;
    }
    let identity = query_timestamp_identity(state)?;
    let schema_generation = state.query_grid.schema_generation()?;
    let metadata = state
        .query_grid
        .column_metadata()
        .into_iter()
        .find(|metadata| metadata.name == column)?;
    if !timestamp_host::is_timestamp_type(&metadata.data_type) {
        return None;
    }
    let override_mode = state
        .timestamp_overrides
        .get(&timestamp_controls_host::key(&identity, column))
        .copied();
    Some(grid::HeaderTimestampOptions {
        mode: override_mode.unwrap_or(state.settings.settings.default_timestamp_mode),
        use_global_default: override_mode.is_none(),
        context: grid::HeaderTimestampContext {
            profile_id: identity.profile_id,
            database: identity.database,
            table: identity.table,
            tab_id: String::new(),
            page_generation: state.query_generation,
            schema_generation,
        },
    })
}

fn query_header_timestamp_action(
    state: &mut State,
    column: &str,
    context: &grid::HeaderTimestampContext,
    action: grid::HeaderTimestampAction,
    _tx: &mut Tx,
) {
    if state.route != Route::Sql {
        return;
    }
    let Some(identity) = query_timestamp_identity(state) else {
        return;
    };
    let context_identity = timestamp_controls_host::TableIdentity {
        profile_id: context.profile_id.clone(),
        database: context.database.clone(),
        table: context.table.clone(),
    };
    let current_column = state
        .query_grid
        .column_metadata()
        .into_iter()
        .find(|metadata| metadata.name == column);
    if identity != context_identity
        || state.query_generation != context.page_generation
        || state.query_grid.schema_generation() != Some(context.schema_generation)
        || !current_column
            .is_some_and(|metadata| timestamp_host::is_timestamp_type(&metadata.data_type))
    {
        return;
    }
    let mode = match action {
        grid::HeaderTimestampAction::Raw => Some(settings::TimestampDisplayMode::Raw),
        grid::HeaderTimestampAction::Local => Some(settings::TimestampDisplayMode::Local),
        grid::HeaderTimestampAction::Utc => Some(settings::TimestampDisplayMode::Utc),
        grid::HeaderTimestampAction::Relative => Some(settings::TimestampDisplayMode::Relative),
        grid::HeaderTimestampAction::UseGlobalDefault => None,
    };
    timestamp_controls_host::set(&mut state.timestamp_overrides, &identity, column, mode);
    if let Some(handle) = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|h| h.clone())) {
        queue_timestamp_reformat(state, handle);
    }
}

fn generation_is_current(current: u64, request: u64) -> bool {
    current == request
}

/// A query that never reached a worker has no completion to settle it. Mirror
/// the Explain dispatch path: settle Running to Failed with the real cause so
/// the spinner cannot latch and browse auto-refresh is not paused by an armed
/// token. The controller token stays armed for an explicitly delivered error.
fn settle_unstarted_query(s: &mut State, cause: &str) {
    let message = format!("Query could not be started — {cause}");
    s.query_model
        .controller
        .settle_unstarted_query(message.as_str());
    s.query_model.message = message.clone();
    s.query_model.error = Some(message);
    s.query_model.active_token = None;
    s.query_model.load_more_in_flight = false;
    s.query_model.load_more_unavailable = true;
    s.query_model.result_rows = 0;
    s.query_model.has_more = false;
    s.query_model.result_is_status_page = false;
    s.query_model.last_run_sql.clear();
    clear_query_grid_state(s);
}

/// A panic on either side of the worker boundary must leave a terminal state,
/// never a console stuck on Running. The controller owns the redacted copy.
fn settle_query_worker_panic(s: &mut State) {
    s.query_model.controller.settle_worker_panic();
    s.query_model.message = query::worker_panic_message().into();
    s.query_model.error = Some(query::worker_panic_message().into());
    s.query_model.active_token = None;
    s.query_model.load_more_in_flight = false;
    s.query_model.result_rows = 0;
    s.query_model.has_more = false;
    s.query_model.result_is_status_page = false;
    s.query_model.last_run_sql.clear();
    clear_query_grid_state(s);
}

/// Drop the installed query result. Installs a bounded zero-column page so no
/// stale grid survives under an error banner or an EXPLAIN plan.
fn clear_query_grid_state(s: &mut State) {
    let empty = TablePageRecord {
        columns: None,
        column_chunks: Vec::new(),
        offset: 0,
        page_size: 0,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 0,
        column_count: 0,
        schema_generation: s.query_grid.schema_generation().unwrap_or(1),
        effective_sort: None,
    };
    if let Ok(prepared) = grid::prepare_page("query:explain-cleared", &empty, None) {
        s.query_grid.install_page(prepared);
    }
    s.query_prepared = None;
    s.query_model.result_rows = 0;
    s.query_model.has_more = false;
    s.query_model.last_run_sql.clear();
    s.query_model.load_more_in_flight = false;
    s.query_model.load_more_unavailable = false;
}

/// Guard the shared completion trampoline with the controller's result gates.
/// A late page or a failed continuation for a superseded run must not clear a
/// newer run's token or overwrite its status.
fn query_completed_guarded(
    s: &mut State,
    generation: u64,
    result: Result<query::QueryRunResult, my_dbms_ffi::ExplorerError>,
) -> bool {
    if !is_partial_query_result(result.as_ref().ok())
        && !s.query_model.controller.is_current_run(generation)
    {
        return false;
    }
    if s.query_model.load_more_in_flight && result.is_err() {
        let failure = s
            .query_model
            .active_token
            .as_ref()
            .and_then(|token| token.continuation_failure())
            .map(|failure| failure.message().to_owned());
        if !s
            .query_model
            .controller
            .accept_failed_continuation(generation)
        {
            return false;
        }
        let message = failure.unwrap_or_else(|| "Could not load more rows.".into());
        s.query_model.load_more_in_flight = false;
        s.query_model.load_more_unavailable = true;
        s.query_model.error = Some(message.clone());
        s.query_model.message = message;
        s.query_model.active_token = None;
        return true;
    }
    query::query_view::query_completed(s, generation, result)
}

fn invalidate_query_context(s: &mut State) {
    if let Some(model) = s.cell_editor.as_mut() {
        model.cancel();
    }
    s.cell_editor = None;
    s.cell_editor_session = s.cell_editor_session.wrapping_add(1);
    s.query_model.controller.cancel();
    s.query_model.active_token = None;
    // Any Load more request from the context being left is fenced, so its
    // completion cannot clear the flag. Reset it here as well as in the tab
    // runtime so invalidation paths without a snapshot cannot strand it.
    s.query_model.load_more_in_flight = false;
    s.query_model.run_started_at = None;
    s.query_model.last_run_context = None;
    s.query_model.last_run_from_selection = false;
    s.query_model.last_run_source.clear();
    s.query_history_open = false;
    s.query_model.message = "Write a query and press Command-Return".into();
    s.query_model.error = None;
    dismiss_sql_completion_on_leave(s);
    s.query_context_key = None;
    next_generation(&mut s.query_generation);
    // Find and page-local sort describe the result that is being left behind.
    // Drop them so they never appear on a tab that never had them, and re-arm
    // both fences to the new generation; otherwise typing into find is rejected
    // as stale until a fresh query runs.
    close_query_find(s, None);
    s.query_local_sort = None;
    s.query_grid.set_local_sort_enabled(false);
    s.query_local_sort_generation = s.query_generation;
}

/// Shape a worker page on its own thread. A page the grid cannot display is
/// not bad SQL, so flag the token before mapping the failure onto the FFI
/// error; the controller uses that flag to report a display problem instead.
fn prepare_dispatched_query_result(
    request: &query::QueryExecutionRequest,
    result: query::QueryRunResult,
    timestamp_mode: settings::TimestampDisplayMode,
    timestamp_now: i64,
) -> (
    Result<query::QueryRunResult, my_dbms_ffi::ExplorerError>,
    Option<grid::PreparedGridPage>,
) {
    let decoded = query::catch_worker_panic(|| {
        grid::prepare_page_with_timestamps(
            format!(
                "query:{}:{}:{}",
                request.profile_id, request.database, request.generation
            ),
            &result.page,
            None,
            timestamp_mode,
            timestamp_now,
        )
    });
    match decoded {
        Ok(Ok(prepared)) => (Ok(result), Some(prepared)),
        Ok(Err(_)) => {
            request.token.set_page_shape_failure();
            (Err(my_dbms_ffi::ExplorerError::QueryDecode), None)
        }
        Err(_) => {
            request.token.set_worker_panic();
            (Err(my_dbms_ffi::ExplorerError::Explorer), None)
        }
    }
}

/// True when a worker page carries the notice that a stop arrived after some
/// statements had already completed. Those rows are partial, not a full run.
fn is_partial_query_result(result: Option<&query::QueryRunResult>) -> bool {
    result
        .and_then(|value| value.rerun_notice.as_deref())
        .is_some_and(|notice| notice.contains(query::PARTIAL_RESULT_NOTICE))
}

fn query_completion_is_current(
    state: &State,
    context_key: &(String, String),
    tab_id: &str,
    host_generation: u64,
    controller_generation: u64,
) -> bool {
    query::query_view::QueryConsoleHost::query_context(state).is_some_and(|context| {
        context.profile_id == context_key.0 && context.database == context_key.1
    }) && state
        .tabs
        .as_ref()
        .is_some_and(|tabs| tabs.active().id == tab_id)
        && state.query_generation == host_generation
        && state.query_model.controller.generation() == controller_generation
}

/// A cancelled run's generation is fenced out by `query_completion_is_current`.
/// Its partial page is the one exception: keep the same context/tab/host
/// fences, and require the controller to still be in the cancelled state for
/// that exact generation, so a newer run can never inherit the stale rows.
fn query_completion_is_current_or_partial(
    state: &State,
    context_key: &(String, String),
    tab_id: &str,
    host_generation: u64,
    generation: u64,
    result: &Result<Option<query::QueryRunResult>, my_dbms_ffi::ExplorerError>,
) -> bool {
    if query_completion_is_current(state, context_key, tab_id, host_generation, generation) {
        return true;
    }
    is_partial_query_result(result.as_ref().ok().and_then(|value| value.as_ref()))
        && query::query_view::QueryConsoleHost::query_context(state).is_some_and(|context| {
            context.profile_id == context_key.0 && context.database == context_key.1
        })
        && state
            .tabs
            .as_ref()
            .is_some_and(|tabs| tabs.active().id == tab_id)
        && state.query_generation == host_generation
        && matches!(
            state.query_model.controller.state(),
            query::QueryConsoleState::Cancelled {
                generation: cancelled
            } if *cancelled == generation
        )
}

fn dismiss_sql_completion_on_leave(s: &mut State) {
    query::query_completion::dismiss_completion(s);
    s.sql_completion_editor_focused = false;
}

fn change_route(s: &mut State, route: Route, tx: &mut Tx) {
    if s.route != route {
        s.auto_refresh_pending = None;
        if s.route == Route::Sql {
            dismiss_sql_completion_on_leave(s);
        }
    }
    s.route = route;
    tabs_host::focus_surface(s, tx);
}

/// A popup belongs to the editor that requested it. If Rune moves focus to a
/// different control while it is visible, drop it instead of leaving a stale
/// suggestion list floating over another surface.
fn dismiss_completion_on_focus_loss(s: &mut State, focused: Option<&str>) {
    let in_editor = focused == Some("sql-editor");
    if s.sql_completion_editor_focused
        && !in_editor
        && focused.is_some_and(|key| !key.starts_with("query-completion-"))
        && query::query_completion::completion_visible(s)
    {
        dismiss_sql_completion_on_leave(s);
    }
    s.sql_completion_editor_focused = in_editor;
}

fn show_browse(s: &mut State, tx: &mut Tx) {
    change_route(s, Route::Browse, tx);
    tabs_host::navigation_changed(s);
}
fn show_sql(s: &mut State, tx: &mut Tx) {
    change_route(s, Route::Sql, tx);
    tabs_host::navigation_changed(s);
}
fn show_settings(s: &mut State, tx: &mut Tx) {
    change_route(s, Route::Settings, tx);
    if !s.settings_loaded && !s.settings.loading && !s.settings.load_failed {
        if s.engine.is_some() {
            s.settings_loaded = true;
            settings_view::request_load(s);
        } else {
            s.settings.fail_load_unavailable();
        }
    }
}

/// ⌘⌥1/2/3 jump straight to the three workspace routes (Browse, Query, Overview).
fn route_shortcut(s: &mut State, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if !event.mods.cmd || !event.mods.alt || event.mods.shift || event.mods.ctrl {
        return false;
    }
    let index = match &event.key {
        rune::Key::Command('1') => 1,
        rune::Key::Command('2') => 2,
        rune::Key::Command('3') => 3,
        _ => return false,
    };
    match index {
        1 => show_browse(s, tx),
        2 => show_sql(s, tx),
        3 if s.table.is_some() => {
            overview::request(s);
            tabs_host::focus_surface(s, tx);
        }
        _ => {}
    }
    true
}

fn page_completion_is_current(
    state: &State,
    profile: &str,
    database: &str,
    table: &str,
    tab_id: &str,
    session_id: &str,
    generation: u64,
) -> bool {
    state.profile.as_deref() == Some(profile)
        && state.database.as_deref() == Some(database)
        && state.table.as_deref() == Some(table)
        && state.tabs.as_ref().is_some_and(|tabs| {
            tabs.active().id == tab_id && tabs.active().session_id == session_id
        })
        && generation_is_current(state.page_generation, generation)
}

/// Clears a retained-page error and its failed-load status together, so the
/// footer never keeps showing "Browse failed" after the banner is dismissed.
fn clear_retained_browse_error(s: &mut State) {
    s.retained_data_error = None;
    s.error = None;
    if let Some(status) = s.retained_page_status.take() {
        s.status = status;
    } else if s.status == "Browse failed" {
        s.status.clear();
    }
}

fn return_to_connections(s: &mut State) {
    stash_active_browse_state(s);
    overview::invalidate_overview(s);
    invalidate_query_context(s);
    s.auto_refresh_pending = None;
    s.retained_data_error = None;
    s.retained_page_status = None;
    next_generation(&mut s.quick_connect_generation);
    next_generation(&mut s.database_catalog_generation);
    next_generation(&mut s.table_catalog_generation);
    next_generation(&mut s.page_generation);
    s.quick_connect_pending = None;
    s.profile = None;
    s.database = None;
    s.table = None;
    s.has_page = false;
    s.loading = false;
    s.error = None;
    s.set_connection_status(ConnectionStatus::Disconnected);
    s.database_catalog_loading = false;
    s.database_catalog_error = None;
    s.route = Route::Browse;
}

fn open_new_profile(s: &mut State) {
    next_generation(&mut s.quick_connect_generation);
    if s.quick_connect_pending.take().is_some() {
        s.loading = false;
    }
    next_generation(&mut s.profile_editor_session_id);
    s.profile_editor = Some(profile_editor::ProfileEditorState::default());
}

fn open_edit_profile(s: &mut State) {
    let Some(profile) = s
        .profile
        .as_deref()
        .and_then(|id| s.profiles.iter().find(|profile| profile.id == id))
        .cloned()
    else {
        return;
    };
    populate_profile_editor(s, &profile);
}

fn populate_profile_editor(state: &mut State, profile: &ConnectionProfileRecord) {
    next_generation(&mut state.profile_editor_session_id);
    let mut editor = profile_editor::ProfileEditorState::from_saved_profile(profile);
    editor.set_color_tag(state.color_tags.get(&profile.id).cloned());
    editor.set_environment(profile_form::ProfileEnvironment::from_token(
        state
            .environment_labels
            .get(&profile.id)
            .map(String::as_str),
    ));
    state.profile_editor = Some(editor);
}

fn populate_duplicate_profile_editor(state: &mut State, profile: &ConnectionProfileRecord) {
    next_generation(&mut state.profile_editor_session_id);
    let mut editor = profile_editor::ProfileEditorState::from_duplicated_profile(profile);
    editor.set_color_tag(state.color_tags.get(&profile.id).cloned());
    editor.set_environment(profile_form::ProfileEnvironment::from_token(
        state
            .environment_labels
            .get(&profile.id)
            .map(String::as_str),
    ));
    state.profile_editor = Some(editor);
}

fn upsert_profile(profiles: &mut Vec<ConnectionProfileRecord>, saved: ConnectionProfileRecord) {
    profiles.retain(|profile| profile.id != saved.id);
    profiles.push(saved);
}

/// Mirrors Swift's `profileTestError`: each FFI error class becomes a short,
/// redacted string with no identifiers or paths.
fn profile_action_error_message(
    kind: engine::ProfileActionErrorKind,
    action: profile_editor::ProfileEditorAction,
) -> &'static str {
    use engine::ProfileActionErrorKind as Kind;
    use profile_editor::profile_error_message as Message;
    match kind {
        Kind::InvalidProfile => Message::INVALID_PROFILE,
        Kind::SavedPasswordUnavailable => Message::SAVED_PASSWORD_UNAVAILABLE,
        Kind::ConnectionFailed => Message::CONNECTION_FAILED,
        Kind::TimedOut => Message::TIMED_OUT,
        Kind::DefaultDatabaseUnverifiable => Message::DEFAULT_DATABASE_UNVERIFIABLE,
        Kind::Persistence => Message::PERSISTENCE,
        Kind::Initialization => Message::INITIALIZATION,
        Kind::InvalidConnectionTimeout => Message::INVALID_TIMEOUT,
        Kind::Other => match action {
            profile_editor::ProfileEditorAction::Save => Message::SAVE_FAILED,
            _ => Message::TEST_FAILED,
        },
    }
}

fn complete_profile_editor_action(
    state: &mut State,
    session_id: u64,
    generation: u64,
    action: profile_editor::ProfileEditorAction,
    mutation_generation: Option<(String, u64)>,
    result: Result<engine::ProfileEditorResult, engine::ProfileActionError>,
) {
    match result {
        Ok(engine::ProfileEditorResult::Saved(saved)) => {
            let saved_id = saved.id.clone();
            let saved_name = saved.name.clone();
            if let Some((requested_id, mutation_id)) = mutation_generation {
                if requested_id != saved_id
                    || state.profile_mutations.latest_successful(&saved_id) != Some(mutation_id)
                {
                    return;
                }
            }
            upsert_profile(&mut state.profiles, saved);
            if state.profile_editor_session_id != session_id {
                return;
            }
            let accepted = state.profile_editor.as_mut().is_some_and(|editor| {
                editor.finish(generation, Ok(format!("Saved {saved_name}.")))
            });
            if accepted {
                state.profile_editor = None;
                next_generation(&mut state.profile_editor_session_id);
                choose_profile(state, saved_id);
            }
        }
        Ok(engine::ProfileEditorResult::Tested) => {
            if state.profile_editor_session_id == session_id {
                if let Some(editor) = state.profile_editor.as_mut() {
                    editor.finish(generation, Ok("Connection succeeded.".into()));
                }
            }
        }
        Err(error) => {
            let message = profile_action_error_message(error.kind, action);
            if state.profile_editor_session_id == session_id {
                if let Some(editor) = state.profile_editor.as_mut() {
                    editor.finish(generation, Err(message.into()));
                }
            }
        }
    }
}

fn install_grid_page(
    grid: &mut grid::GridState,
    table_key: &str,
    same_table: bool,
    prepared: grid::PreparedGridPage,
    has_primary_key: bool,
) {
    let mut widths_by_name = HashMap::new();
    if same_table {
        for (index, column) in grid.column_metadata().iter().enumerate() {
            if let Some(width) = grid
                .column_identity_at(index)
                .and_then(|id| grid.table_state().column_width(id))
            {
                widths_by_name.insert(column.name.clone(), width);
            }
        }
    }
    grid.install_page(prepared);
    let current_rows = (0..grid.row_count())
        .filter_map(|index| grid.row_identity_at(index).map(str::to_owned))
        .collect::<HashSet<_>>();
    let stale_selection = grid
        .table_state()
        .selected()
        .any(|id| !current_rows.contains(id));
    let stale_cursor = grid
        .table_state()
        .cursor()
        .is_some_and(|id| !current_rows.contains(id));
    if !has_primary_key || same_table && (stale_selection || stale_cursor) {
        let sort = grid
            .table_state()
            .sort()
            .map(|(column, direction)| (column.to_owned(), direction));
        let mut table = TableState::new()
            .key(format!("grid:{table_key}"))
            .multi_select(true);
        if let Some((column, direction)) = sort {
            if (0..grid.column_count())
                .any(|index| grid.column_identity_at(index) == Some(column.as_str()))
            {
                table.set_sort(column, direction);
            }
        }
        *grid.table_state_mut() = table;
    }
    let columns = grid.column_metadata();
    for (index, column) in columns.iter().enumerate() {
        let restore = widths_by_name.get(&column.name).copied().and_then(|width| {
            grid.column_identity_at(index)
                .map(|id| (id.to_owned(), width))
        });
        if let Some((id, width)) = restore {
            grid.table_state_mut().set_column_width(id, width);
        }
    }
}

#[cfg(test)]
fn profile_option_label(profiles: &[ConnectionProfileRecord], index: usize) -> Option<String> {
    let profile = profiles.get(index)?;
    let duplicate_count = profiles
        .iter()
        .filter(|candidate| candidate.name == profile.name)
        .count();
    if duplicate_count <= 1 {
        return Some(profile.name.clone());
    }
    let occurrence = profiles[..index]
        .iter()
        .filter(|candidate| candidate.name == profile.name)
        .count()
        + 1;
    Some(format!("{} ({occurrence})", profile.name))
}

#[cfg(test)]
fn profile_id_for_option(profiles: &[ConnectionProfileRecord], option: &str) -> Option<String> {
    profiles
        .iter()
        .enumerate()
        .find(|(index, _)| profile_option_label(profiles, *index).as_deref() == Some(option))
        .map(|(_, profile)| profile.id.clone())
}

fn initial_state() -> State {
    let mut state = State {
        loading: true,
        status: "Loading profiles".into(),
        startup_generation: 1,
        query_editor_height: 340.0,
        query_plan_height: theme::size::query_plan_default,
        clipboard_mode: if cfg!(test) {
            ClipboardMode::Memory
        } else {
            ClipboardMode::System
        },
        ..State::default()
    };
    tabs_host::initialize(&mut state, None);
    state
}

fn apply_startup_accent(state: &mut State, startup_generation: u64, accent: Option<&str>) {
    if state.startup_generation != startup_generation {
        return;
    }
    state.settings.initialize_accent(accent);
}

fn start(handle: rune::AppHandle<State>, startup_generation: u64, recent_revision: u64) {
    std::thread::spawn(move || {
        // Filter Apply only reads cached rules; filesystem access belongs here.
        timestamp_host::preload_local_zone();
        // Only native startup reads preferences. Headless fixtures remain deterministic.
        #[cfg(target_os = "macos")]
        {
            let preferences = settings_view::appearance::AccentPreferences::new(
                settings_view::appearance::NativeAccentPreferenceStore::default(),
            );
            let accent = preferences.stored_color();
            handle.update(move |state, _| {
                apply_startup_accent(state, startup_generation, accent.as_deref())
            });
        }
        let result = engine::open_default_state().map(|(engine, profiles)| {
            let quick_connects = engine.recent_quick_connects();
            let startup_mode = engine
                .read_app_setting(settings::keys::STARTUP_MODE.to_owned())
                .ok()
                .flatten();
            let recent_tables = table_sidebar_navigation::RecentContextHistory::decode(
                engine
                    .read_app_setting(settings::keys::RECENT_TABLES.to_owned())
                    .ok()
                    .flatten()
                    .as_deref(),
            );
            let saved_json = engine
                .read_app_setting(settings::keys::SAVED_SESSION.to_owned())
                .ok()
                .flatten();
            let theme_mode = engine
                .read_app_setting(settings::keys::THEME_MODE.to_owned())
                .ok()
                .flatten();
            let timestamp_mode = engine
                .read_app_setting(settings::keys::DEFAULT_TIMESTAMP_MODE.to_owned())
                .ok()
                .flatten()
                .as_deref()
                .and_then(settings::TimestampDisplayMode::parse)
                .unwrap_or(settings::TimestampDisplayMode::DEFAULT);
            let saved_session =
                startup_session::startup_session(startup_mode.as_deref(), saved_json.as_deref())
                    .and_then(|mut session| {
                        let profile_ids = profiles
                            .iter()
                            .map(|profile| profile.id.as_str())
                            .collect::<HashSet<_>>();
                        session.clear_missing_profiles(|id| profile_ids.contains(id));
                        Some(session)
                    });
            let saved_snippets = engine.saved_snippets().unwrap_or_default();
            let color_tags = engine
                .all_color_tags()
                .unwrap_or_default()
                .into_iter()
                .map(|tag| (tag.profile_id, tag.color))
                .collect();
            let environment_labels = engine
                .all_environment_labels()
                .unwrap_or_default()
                .into_iter()
                .map(|label| (label.profile_id, label.environment))
                .collect();
            let folder_colors = connections::decode_folder_colors(
                engine
                    .read_app_setting(settings::keys::FOLDER_COLORS.to_owned())
                    .ok()
                    .flatten()
                    .as_deref(),
            );
            (
                engine,
                profiles,
                quick_connects,
                saved_session,
                timestamp_mode,
                recent_tables,
                theme_mode,
                saved_snippets,
                color_tags,
                environment_labels,
                folder_colors,
            )
        });
        handle.update(move |state, tx| {
            if state.startup_generation != startup_generation {
                return;
            }
            match result {
                Ok((
                    engine,
                    profiles,
                    quick_connects,
                    saved_session,
                    timestamp_mode,
                    recent_tables,
                    theme_mode,
                    saved_snippets,
                    color_tags,
                    environment_labels,
                    folder_colors,
                )) => {
                    if recent_revision == 0
                        && state.recent_table_history_revision == recent_revision
                    {
                        if let Some(history) = recent_tables {
                            state.recent_table_history = history;
                        }
                    }
                    state.status = format!(
                        "{} profile{}",
                        profiles.len(),
                        if profiles.len() == 1 { "" } else { "s" }
                    );
                    state.saved_snippets = saved_snippets;
                    state.color_tags = color_tags;
                    state.environment_labels = environment_labels;
                    state.folder_colors = folder_colors;
                    state.engine = Some(engine);
                    apply_startup_theme(state, theme_mode.as_deref());
                    state.settings.settings.default_timestamp_mode = timestamp_mode;
                    state.profiles = profiles;
                    match quick_connects {
                        Ok(destinations) => {
                            state.quick_connects = destinations;
                            state.quick_connect_error = None;
                        }
                        Err(_) => {
                            state.quick_connects.clear();
                            state.quick_connect_error =
                                Some("Recent destinations could not be loaded.".to_owned());
                        }
                    }
                    state.quick_connects_loaded = true;
                    state.saved_session = saved_session;
                    let saved_for_tabs = state.saved_session.clone();
                    tabs_host::initialize(state, saved_for_tabs);
                    if state.saved_session.is_some() {
                        tabs_host::restore_active(state, false);
                    }
                    // The mounted context strip now owns restored navigation;
                    // avoid rendering the older, non-interactive saved-tab row.
                    state.saved_session = None;
                    state.error = None;
                    state.loading = false;
                    if state.route == Route::Settings {
                        show_settings(state, tx);
                    }
                    let restore_generation = state.startup_generation;
                    startup_host::restore_saved_active(state, restore_generation);
                }
                Err(message) => {
                    state.error = Some(message);
                    state.status = "Engine unavailable".into();
                    state.loading = false;
                    state.quick_connects_loaded = true;
                }
            }
        });
    });
}

fn retry_startup(state: &mut State) {
    let handle = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|handle| handle.clone()));
    if let Some(handle) = handle {
        state.loading = true;
        next_generation(&mut state.startup_generation);
        state.error = None;
        state.quick_connect_error = None;
        state.quick_connects_loaded = false;
        let generation = state.startup_generation;
        start(handle, generation, state.recent_table_history_revision);
    }
}

fn stash_active_browse_state(s: &mut State) {
    let (Some(profile), Some(database), Some(table)) = (
        s.profile.as_deref(),
        s.database.as_deref(),
        s.table.as_deref(),
    ) else {
        return;
    };
    let key = grid_table_key(profile, database, table);
    if s.filter_editor_key.as_deref() == Some(key.as_str()) {
        s.browse.filter_draft = s.filter_editor.draft_rows();
    }
    if s.grid_key.as_deref() == Some(key.as_str()) {
        let metadata = s.grid.column_metadata();
        s.browse.widths = metadata
            .iter()
            .enumerate()
            .filter_map(|(index, column)| {
                let id = s.grid.column_identity_at(index)?;
                Some((column.name.clone(), s.grid.table_state().column_width(id)?))
            })
            .take(512)
            .collect();
        s.browse.selected_row = s.grid.table_state().cursor().map(str::to_owned);
        s.browse.inspected_row = s.inspector.as_ref().map(|row| row.row_identity.clone());
    }
    s.browse.draft_dirty = tabs_host::filter_draft_dirty(s);
    s.ui_sessions.save(
        tabs_host::contextual_ui_key(s, profile, database, table),
        s.browse.clone(),
    );
}

fn request_connection_import(s: &mut State, tx: &mut Tx) {
    startup_host::request_import(s, tx);
}

fn open_quick_connect(s: &mut State, target: RecentQuickConnectRecord) {
    startup_host::open_destination(s, target);
}

/// Starts a profile switch with an unverified connection. Kept as a seam so
/// the Connecting -> Connected/Failed lifecycle can be tested without a live
/// engine or worker thread.
fn begin_profile_connection(s: &mut State, id: String) {
    s.profile = Some(id);
    s.set_connection_status(ConnectionStatus::Connecting);
}

fn choose_profile(s: &mut State, id: String) {
    s.auto_refresh_pending = None;
    next_generation(&mut s.quick_connect_generation);
    s.quick_connect_pending = None;
    s.quick_connect_error = None;
    reset_row_detail_state(s);
    overview::invalidate_overview(s);
    invalidate_query_context(s);
    stash_active_browse_state(s);
    let generation = next_generation(&mut s.database_catalog_generation);
    next_generation(&mut s.table_catalog_generation);
    next_generation(&mut s.page_generation);
    begin_profile_connection(s, id.clone());
    s.database = None;
    s.databases.clear();
    s.recent_databases.clear();
    s.database_search = TextEdit::default();
    s.database_chooser_highlight = None;
    s.table = None;
    s.browse = browse::BrowseState::default();
    s.install_tables(Vec::new());
    s.has_page = false;
    tabs_host::navigation_changed(s);
    s.status = "Loading databases".into();
    s.database_catalog_loading = true;
    s.database_catalog_error = None;
    s.error = None;
    s.loading = true;
    s.database_select_open = true;
    s.database_search.focused = false;
    s.profile_select_open = false;
    s.database_select_open = false;
    s.database_dropdown_open = false;
    if let Some(engine) = s.engine.clone() {
        let wake_handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
        if let Some(handle) = wake_handle {
            std::thread::spawn(move || {
                let result = engine
                    .search_database_catalog(id.clone(), None, false)
                    .map(|catalog| catalog.databases)
                    .map_err(|error| error.to_string());
                let recent_databases = engine.recent_databases(id.clone()).unwrap_or_default();
                handle.update(move |s, _| {
                    if s.profile.as_deref() == Some(&id)
                        && generation_is_current(s.database_catalog_generation, generation)
                    {
                        s.loading = false;
                        s.database_catalog_loading = false;
                        match result {
                            Ok(databases) => {
                                s.palette_database_catalogs
                                    .insert(id.clone(), databases.clone());
                                s.databases = databases;
                                s.recent_databases = recent_databases;
                                s.status = "Choose a database".into();
                                s.database_select_open = true;
                                s.database_search.focused = true;
                                s.database_chooser_highlight = s.database.clone();
                                s.error = None;
                                s.database_catalog_error = None;
                                s.set_connection_status(ConnectionStatus::Connected);
                            }
                            Err(error) => {
                                s.status = "Database catalog failed".into();
                                s.error = Some(error);
                                s.database_catalog_error = s.error.clone();
                                s.set_connection_status(ConnectionStatus::Failed);
                            }
                        }
                    }
                });
            });
        } else {
            s.loading = false;
            s.database_catalog_loading = false;
            s.status = "Engine unavailable".into();
            s.database_catalog_error =
                Some("Database catalog unavailable: app handle is missing.".into());
            s.set_connection_status(ConnectionStatus::Failed);
        }
    } else {
        s.loading = false;
        s.database_catalog_loading = false;
        s.database_catalog_error =
            Some("Database catalog unavailable: engine is not ready.".into());
        s.set_connection_status(ConnectionStatus::Failed);
    }
}

/// Explicit chooser reload and failure retry bypass the durable catalog cache.
fn reload_database_catalog(s: &mut State) {
    let Some(profile_id) = s.profile.clone() else {
        return;
    };
    let generation = next_generation(&mut s.database_catalog_generation);
    s.database_catalog_loading = true;
    s.database_catalog_error = None;
    let Some(engine) = s.engine.clone() else {
        s.database_catalog_loading = false;
        s.database_catalog_error =
            Some("Database catalog unavailable: engine is not ready.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        s.database_catalog_loading = false;
        s.database_catalog_error =
            Some("Database catalog unavailable: app handle is missing.".into());
        return;
    };
    let profile_check = profile_id.clone();
    std::thread::spawn(move || {
        let result = engine
            .search_database_catalog(profile_id.clone(), None, true)
            .map(|catalog| catalog.databases)
            .map_err(|error| error.to_string());
        let recent = engine
            .recent_databases(profile_id.clone())
            .unwrap_or_default();
        handle.update(move |s, _| {
            complete_database_catalog_load(s, &profile_check, generation, result, recent);
        });
    });
}

fn complete_database_catalog_load(
    s: &mut State,
    profile_id: &str,
    generation: u64,
    result: Result<Vec<String>, String>,
    recent: Vec<String>,
) {
    if s.profile.as_deref() != Some(profile_id)
        || !generation_is_current(s.database_catalog_generation, generation)
    {
        return;
    }
    s.database_catalog_loading = false;
    match result {
        Ok(databases) => {
            s.palette_database_catalogs
                .insert(profile_id.to_owned(), databases.clone());
            s.databases = databases;
            s.recent_databases = recent;
            s.database_catalog_error = None;
            s.error = None;
            s.database_select_open = true;
            s.database_search.focused = true;
            start_view::retain_database_chooser_highlight(s);
            s.set_connection_status(ConnectionStatus::Connected);
        }
        Err(error) => {
            s.database_catalog_error = Some(error);
            s.set_connection_status(ConnectionStatus::Failed);
        }
    }
}

thread_local! { static ACTIVE_HANDLE: std::sync::Mutex<Option<rune::AppHandle<State>>> = const { std::sync::Mutex::new(None) }; }

/// Bounded accessor for the UI handle so worker-backed profile mutations can
/// land their completion on the app thread without exposing the thread_local.
pub(crate) fn active_handle() -> Option<rune::AppHandle<State>> {
    ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|handle| handle.clone()))
}

fn choose_database(s: &mut State, name: String) {
    s.auto_refresh_pending = None;
    reset_row_detail_state(s);
    overview::invalidate_overview(s);
    invalidate_query_context(s);
    stash_active_browse_state(s);
    let Some(profile) = s.profile.clone() else {
        return;
    };
    let record_recent = s.database.as_deref() != Some(name.as_str());
    if record_recent {
        s.recent_databases.retain(|recent| recent != &name);
        s.recent_databases.insert(0, name.clone());
        s.recent_databases.truncate(5);
    }
    let generation = next_generation(&mut s.table_catalog_generation);
    next_generation(&mut s.page_generation);
    s.database = Some(name.clone());
    s.set_connection_status(ConnectionStatus::Connecting);
    s.table = None;
    tabs_host::navigation_changed(s);
    s.browse = browse::BrowseState::default();
    s.install_tables(Vec::new());
    s.has_page = false;
    s.retained_data_error = None;
    s.retained_page_status = None;
    s.status = "Loading tables".into();
    s.error = None;
    s.loading = true;
    s.database_select_open = false;
    s.database_dropdown_open = false;
    s.database_chooser_highlight = None;
    // Choosing a database lands the user in the table catalog: put the
    // caret in its search so the next keys pick a table.
    s.table_search.focused = true;
    let Some(engine) = s.engine.clone() else {
        s.loading = false;
        s.status = "Engine unavailable".into();
        s.set_connection_status(ConnectionStatus::Failed);
        return;
    };
    let pins = engine
        .pinned_tables(profile.clone(), name.clone())
        .unwrap_or_default();
    let pinned_names: HashSet<String> = pins.iter().map(|pin| pin.table_name.clone()).collect();
    s.pinned_tables = pins;
    let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
    if let Some(handle) = handle {
        std::thread::spawn(move || {
            if record_recent {
                let _ = engine.record_recent_database(profile.clone(), name.clone());
            }
            let result = crate::engine::table_catalog(engine, profile.clone(), name.clone(), false);
            handle.update(move |s, _| {
                if s.profile.as_deref() == Some(&profile)
                    && s.database.as_deref() == Some(&name)
                    && generation_is_current(s.table_catalog_generation, generation)
                {
                    match result {
                        Ok(tables) => {
                            s.palette_table_catalogs
                                .insert((profile.clone(), name.clone()), tables.clone());
                            s.install_tables(table_sidebar_navigation::order_tables_with_pins(
                                tables,
                                &pinned_names,
                            ));
                            s.status = "Choose a table".into();
                            s.loading = false;
                            s.error = None;
                            s.set_connection_status(ConnectionStatus::Connected);
                        }
                        Err(e) => {
                            s.status = "Table catalog failed".into();
                            s.error = Some(e);
                            s.loading = false;
                            s.set_connection_status(ConnectionStatus::Failed);
                        }
                    }
                }
            });
        });
    } else {
        s.loading = false;
        s.status = "Engine unavailable".into();
        s.set_connection_status(ConnectionStatus::Failed);
    }
}

fn refresh_table_catalog(s: &mut State) {
    let (Some(profile), Some(database), Some(engine)) =
        (s.profile.clone(), s.database.clone(), s.engine.clone())
    else {
        return;
    };
    let generation = next_generation(&mut s.table_catalog_generation);
    s.status = "Refreshing table catalog".into();
    s.error = None;
    s.loading = true;
    s.set_connection_status(ConnectionStatus::Connecting);
    let pinned_names: HashSet<String> = s
        .pinned_tables
        .iter()
        .filter(|pin| pin.profile_id == profile && pin.database_name == database)
        .map(|pin| pin.table_name.clone())
        .collect();
    let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
    if let Some(handle) = handle {
        std::thread::spawn(move || {
            let result =
                crate::engine::table_catalog(engine, profile.clone(), database.clone(), true);
            handle.update(move |s, _| {
                if s.profile.as_deref() == Some(&profile)
                    && s.database.as_deref() == Some(&database)
                    && generation_is_current(s.table_catalog_generation, generation)
                {
                    s.loading = false;
                    match result {
                        Ok(tables) => {
                            s.palette_table_catalogs
                                .insert((profile.clone(), database.clone()), tables.clone());
                            s.install_tables(table_sidebar_navigation::order_tables_with_pins(
                                tables,
                                &pinned_names,
                            ));
                            s.status = "Table catalog refreshed".into();
                            s.error = None;
                            s.set_connection_status(ConnectionStatus::Connected);
                            if s.table
                                .as_ref()
                                .is_some_and(|table| !s.tables.contains(table))
                            {
                                overview::invalidate_overview(s);
                                s.table = None;
                                s.has_page = false;
                                next_generation(&mut s.page_generation);
                            }
                        }
                        Err(error) => {
                            s.status = "Table catalog refresh failed".into();
                            s.error = Some(error);
                            s.set_connection_status(ConnectionStatus::Failed);
                        }
                    }
                }
            });
        });
    } else {
        s.loading = false;
        s.status = "Engine unavailable".into();
        s.set_connection_status(ConnectionStatus::Failed);
    }
}

/// A new snapshot or connection-context switch owns a different row, so the
/// previous selection and its column filter must not survive. Mirrors Swift's
/// `resetRowDetailState` called on every snapshot install and context switch.
fn reset_row_detail_state(s: &mut State) {
    s.inspector = None;
    s.inspector_filter.replace_text(String::new());
}

fn choose_table(s: &mut State, name: String, refresh: bool) {
    s.auto_refresh_pending = None;
    s.table_sidebar_highlight = None;
    // Picking a table ends the sidebar search: its query would otherwise keep
    // hiding the table the user just opened, and the search field must not keep
    // owning the keyboard after the table is open.
    s.table_search.replace_text(String::new());
    s.table_search.focused = false;
    overview::invalidate_overview(s);
    reset_row_detail_state(s);
    if let Some(model) = s.cell_editor.as_mut() {
        model.cancel();
    }
    s.cell_editor = None;
    s.cell_editor_session = s.cell_editor_session.wrapping_add(1);
    stash_active_browse_state(s);
    let bypass_key = (
        s.profile.clone().unwrap_or_default(),
        s.database.clone().unwrap_or_default(),
        name.clone(),
    );
    let bypass_saved = s.sidebar_bypass_target.as_ref() == Some(&bypass_key);
    if bypass_saved {
        s.sidebar_bypass_target = None;
    }
    if s.table.as_deref() != Some(name.as_str()) {
        s.has_page = false;
        s.filter_editor_key = None;
        let ui_key = tabs_host::contextual_ui_key(
            s,
            s.profile.as_deref().unwrap_or_default(),
            s.database.as_deref().unwrap_or_default(),
            &name,
        );
        s.browse = if bypass_saved {
            browse::BrowseState::default()
        } else {
            s.ui_sessions.get(&ui_key)
        };
        s.filter_editor
            .restore(&[], &s.browse.filters, &s.browse.filter_draft);
        // The filter editor is part of the table surface: a fresh visit always
        // shows it, never a collapsed "+ Filter" bar.
        s.filter_editor_expanded = true;
        s.filter_value.replace_text(
            s.browse
                .filters
                .first()
                .and_then(|filter| filter.value.clone())
                .unwrap_or_default(),
        );
        s.filter_column = s.browse.filters.first().map(|filter| filter.column.clone());
    }
    s.table = Some(name.clone());
    tabs_host::navigation_changed(s);
    startup_host::record_destination(s);
    s.browse.fetch_mode = keyset_fetch_mode(s, refresh);
    // A fresh table visit with no in-memory sort is the one place a durable
    // per-table sort applies. In-flight loads are fenced below so a stale
    // completion cannot reorder a different table or tab.
    let preference_target = (!bypass_saved && s.browse.sort.is_none())
        .then(|| (s.profile.clone(), s.database.clone(), name.clone()))
        .and_then(|(profile, database, table)| Some((profile?, database?, table)));
    if let Some((profile, database, table)) = preference_target {
        if let (Some(engine), Some(handle)) = (
            s.engine.clone(),
            ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())),
        ) {
            let load = browse::SortPreferenceLoad {
                profile: profile.clone(),
                database: database.clone(),
                table: table.clone(),
                tab_id: tabs_host::active_session_id(s),
                generation: next_generation(&mut s.page_generation),
                refresh,
            };
            s.pending_sort_preference = Some(load.clone());
            s.loading = true;
            std::thread::spawn(move || {
                let result = engine.read_table_browse_preference(profile, database, table);
                handle.update(move |state, _| {
                    if !sort_preference_load_current(state, &load) {
                        return;
                    }
                    state.pending_sort_preference = None;
                    if let Ok(preference) = result {
                        apply_saved_browse_preference(&mut state.browse, preference);
                    }
                    request_table_page(state, load.refresh, None);
                });
            });
            return;
        }
    }
    request_table_page(s, refresh, None);
}

/// Apply a durable browse preference to a fresh session. An in-memory sort or
/// filter always wins over the saved record, and a saved record without one
/// leaves the default fallback in place. Local sort is never carried by the
/// durable record.
fn apply_saved_browse_preference(
    browse: &mut browse::BrowseState,
    preference: Option<TableBrowsePreferenceRecord>,
) -> bool {
    let Some(preference) = preference else {
        return false;
    };
    let mut changed = false;
    if browse.sort.is_none() {
        if let Some(sort) = preference.sort {
            browse.sort = Some(sort);
            changed = true;
        }
    }
    if browse.filters.is_empty() && browse.filter_draft.is_empty() && !preference.filters.is_empty()
    {
        browse.filters = preference.filters;
        changed = true;
    }
    changed
}

/// A durable sort load only lands for the table and tab that started it.
fn sort_preference_load_current(s: &State, load: &browse::SortPreferenceLoad) -> bool {
    s.pending_sort_preference.as_ref() == Some(load)
        && s.profile.as_deref() == Some(load.profile.as_str())
        && s.database.as_deref() == Some(load.database.as_str())
        && s.table.as_deref() == Some(load.table.as_str())
        && tabs_host::active_session_id(s) == load.tab_id
}

fn browse_preference_revision(state: &State, key: &(String, String, String)) -> u64 {
    state
        .browse_preference_revisions
        .get(key)
        .copied()
        .unwrap_or(0)
}

fn bump_browse_preference_revision(state: &mut State, key: (String, String, String)) -> u64 {
    let next = browse_preference_revision(state, &key).wrapping_add(1);
    state.browse_preference_revisions.insert(key, next);
    next
}

/// Guards the preference read-modify-write. Any context, filter or sort
/// change, revision bump, or preference change between the two reads aborts
/// the save.
fn browse_save_still_current(
    state: &State,
    profile: &str,
    database: &str,
    table: &str,
    filters: &[TableFilterInput],
    sort: &Option<TableSortInput>,
    revision: u64,
    existing: &Option<TableBrowsePreferenceRecord>,
    rechecked: &Option<TableBrowsePreferenceRecord>,
) -> bool {
    state.profile.as_deref() == Some(profile)
        && state.database.as_deref() == Some(database)
        && state.table.as_deref() == Some(table)
        && state.browse.filters.as_slice() == filters
        && state.browse.sort == *sort
        && browse_preference_revision(
            state,
            &(profile.to_owned(), database.to_owned(), table.to_owned()),
        ) == revision
        && rechecked == existing
}

/// Persist this table's applied filters and database sort as one snapshot.
/// A stale save is dropped when the context, revision, sort or filters moved on.
pub(crate) fn persist_browse_preference(s: &State) {
    let (Some(profile), Some(database), Some(table)) =
        (s.profile.clone(), s.database.clone(), s.table.clone())
    else {
        return;
    };
    let Some(engine) = s.engine.clone() else {
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    let filters = s.browse.filters.clone();
    let sort = s.browse.sort.clone();
    let key = (profile.clone(), database.clone(), table.clone());
    let revision = browse_preference_revision(s, &key);
    let tab_id = tabs_host::active_session_id(s);
    std::thread::spawn(move || {
        let existing = engine
            .read_table_browse_preference(profile.clone(), database.clone(), table.clone())
            .ok()
            .flatten();
        let rechecked = engine
            .read_table_browse_preference(profile.clone(), database.clone(), table.clone())
            .ok()
            .flatten();
        handle.update(move |state, _| {
            if tabs_host::active_session_id(state) != tab_id
                || !browse_save_still_current(
                    state, &profile, &database, &table, &filters, &sort, revision, &existing,
                    &rechecked,
                )
            {
                return;
            }
            bump_browse_preference_revision(state, key.clone());
            let engine = state.engine.clone();
            std::thread::spawn(move || {
                if let Some(engine) = engine {
                    let _ = engine.save_table_browse_preference(
                        profile,
                        database,
                        table,
                        TableBrowsePreferenceRecord { filters, sort },
                    );
                }
            });
        });
    });
}

/// A fresh default-order page can seed a continuation cursor, and a revisited
/// keyset page must reuse its retained snapshot. Every other context (explicit
/// refresh, custom sort, or a non-zero page jump without a cursor) stays on the
/// OFFSET path; the connector reports no cursor for ineligible tables.
fn keyset_fetch_mode(s: &State, refresh: bool) -> browse::PageFetchMode {
    if refresh || s.browse.sort.is_some() || !s.browse.secondary_sorts.is_empty() {
        return browse::PageFetchMode::Offset;
    }
    if s.browse.keyset_cursor.is_some() || s.browse.offset == 0 {
        browse::PageFetchMode::Keyset
    } else {
        browse::PageFetchMode::Offset
    }
}

fn take_pending_recent_visit(
    state: &mut State,
    profile: &str,
    database: &str,
    table: &str,
) -> bool {
    let target = (profile.to_owned(), database.to_owned(), table.to_owned());
    if state.pending_recent_visit.as_ref() == Some(&target) {
        state.pending_recent_visit = None;
        true
    } else {
        false
    }
}

fn request_table_page(s: &mut State, refresh: bool, sort: Option<TableSortInput>) {
    request_table_page_inner(s, refresh, sort, false);
}

/// Poll-driven refresh. Remember the request generation so only its own
/// completion can clear the flag or raise the supplementary failure toast.
fn request_auto_refresh_page(s: &mut State) {
    let generation_before = s.page_generation;
    request_table_page(s, true, None);
    s.auto_refresh_pending = (s.page_generation != generation_before).then_some(s.page_generation);
}

/// Filter-driven reload. The request keeps its generation token but uses a
/// local loading flag, so the retained grid stays mounted and only the thin
/// strip under the filters appears. The footer status stays the source of
/// truth; no full-page loading pane is introduced.
pub(crate) fn request_filter_page(s: &mut State) {
    request_table_page_inner(s, true, None, true);
}

fn request_table_page_inner(
    s: &mut State,
    refresh: bool,
    sort: Option<TableSortInput>,
    local_loading: bool,
) {
    // Consume the one-shot status now: it belongs only to the refresh that
    // immediately follows the write that produced it. A later request sees
    // None, and a superseded completion drops the status with its page.
    let refresh_status = s.pending_refresh_status.take();
    let keyset = matches!(s.browse.fetch_mode, browse::PageFetchMode::Keyset);
    s.browse.fetch_mode = browse::PageFetchMode::Offset;
    let cursor = if keyset {
        s.browse.keyset_cursor.clone()
    } else {
        s.browse.keyset_cursor = None;
        None
    };
    let (Some(profile), Some(database), Some(table)) =
        (s.profile.clone(), s.database.clone(), s.table.clone())
    else {
        s.browse.filter_loading = false;
        s.browse_refresh.complete_current();
        return;
    };
    let Some(engine) = s.engine.clone() else {
        let tab_id = s
            .tabs
            .as_ref()
            .map(|tabs| tabs.active().id.clone())
            .unwrap_or_default();
        s.loading = false;
        s.browse.filter_loading = false;
        s.status = "Engine unavailable".into();
        s.set_connection_status(ConnectionStatus::Failed);
        navigation_host::page_failed(s, &tab_id, &profile, &database, &table);
        s.browse_refresh.complete_current();
        return;
    };
    clear_local_sort(s);
    // Only an explicit refresh invalidates a measured exact count. Pagination
    // and sort changes reuse the same filtered set, so the exact count stays.
    if refresh {
        s.row_count.invalidate_exact();
    }
    browse_refresh_host::reconcile_count_context(s);
    let generation = next_generation(&mut s.page_generation);
    let tab_id = s
        .tabs
        .as_ref()
        .map(|tabs| tabs.active().id.clone())
        .unwrap_or_default();
    let session_id = tabs_host::active_session_id(s);
    s.ui_sessions.save(
        tabs_host::contextual_ui_key(s, &profile, &database, &table),
        s.browse.clone(),
    );
    let browse_state = s.browse.clone();
    let presentation_key = tabs_host::contextual_ui_key(s, &profile, &database, &table);
    clear_browse_diff(s, &presentation_key);
    let diff_baseline = s.browse_presentation.comparison_baseline(&presentation_key);
    let key = grid_table_key(&profile, &database, &table);
    // Any new request makes a retained page for this table stale: it may be
    // answered by the Rust session, but the UI page it would restore predates
    // this request's filters/sort/offset or the write that triggered it.
    s.browse_retained.note_request(&key);
    let cached_columns =
        (s.grid_key.as_deref() == Some(key.as_str())).then(|| s.grid.column_metadata());
    let timestamp_mode = s.settings.settings.default_timestamp_mode;
    let timestamp_now = timestamp_host::now_unix_seconds();
    s.retained_page_status = s.has_page.then(|| s.status.clone());
    s.status = if sort.is_some() {
        "Sorting page".into()
    } else {
        "Loading page".into()
    };
    s.error = None;
    s.retained_data_error = None;
    if local_loading {
        s.browse.filter_loading = true;
    } else {
        s.browse.filter_loading = false;
        s.loading = true;
    }
    s.table_load_started_at = Some(browse_refresh_host::monotonic_now());
    s.table_load_elapsed_secs = 0;
    let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|x| x.clone()));
    if let Some(handle) = handle {
        std::thread::spawn(move || {
            let _ = engine.ensure_foreign_keys(&profile, &database, &table);
            let multi_sorts = browse_state.secondary_sorts.clone();
            let effective_sort = sort.or(browse_state.sort.clone());
            let diff_request = TableBrowseInput {
                offset: browse_state.offset,
                page_size: browse_state.page_size,
                sort: effective_sort.clone(),
                filters: browse_state.filters.clone(),
                default_sort: None,
            };
            let displayed_request = diff_request.clone();
            let result = if multi_sorts.is_empty() {
                let page_api = engine::FfiBrowsePageApi::new(engine);
                engine::browse_page_for_session_with_mode(
                    &page_api,
                    session_id.clone(),
                    engine::BrowsePageRequest {
                        profile_id: profile.clone(),
                        database: database.clone(),
                        table: table.clone(),
                        sort: effective_sort,
                        offset: browse_state.offset,
                        page_size: browse_state.page_size,
                        filters: browse_state.filters.clone(),
                        refresh,
                    },
                    cursor,
                    keyset,
                )
            } else {
                engine
                    .browse_page_in_session_with_sorts(
                        session_id.clone(),
                        profile.clone(),
                        database.clone(),
                        table.clone(),
                        diff_request.clone(),
                        multi_sorts.clone(),
                        refresh,
                        None,
                    )
                    .map(|page| my_dbms_ffi::KeysetBrowsePageRecord {
                        page,
                        next_primary_key: None,
                    })
                    .map_err(|error| error.to_string())
            }
            .and_then(|record| {
                let next_primary_key = record.next_primary_key;
                let page = record.page;
                let has_more = page.has_more;
                let row_count = page.row_count;
                let page_offset = page.offset;
                let metadata = page.columns.as_deref().or(cached_columns.as_deref());
                let has_primary_key = metadata
                    .is_some_and(|columns| columns.iter().any(|column| column.column_key == "PRI"));
                let prepared = grid::prepare_page_with_timestamps(
                    key.clone(),
                    &page,
                    cached_columns.as_deref(),
                    timestamp_mode,
                    timestamp_now,
                )
                .map_err(|_| "The table page could not be decoded".to_owned())?;
                let diff_page = snapshot_diff::DiffPage::from_record(
                    presentation_key.clone(),
                    diff_request,
                    multi_sorts,
                    cached_columns.as_deref().unwrap_or(&[]),
                    &page,
                );
                let prepared_diff =
                    diff_page.map(|page| prepare_browse_diff(page, diff_baseline, refresh));
                Ok((
                    prepared,
                    has_primary_key,
                    has_more,
                    row_count,
                    page_offset,
                    prepared_diff,
                    next_primary_key,
                ))
            });
            let timestamp_handle = handle.clone();
            handle.update(move |s, _| {
                complete_table_page(
                    s,
                    PageCompletion {
                        profile,
                        database,
                        table,
                        tab_id,
                        session_id,
                        generation,
                        key,
                        presentation_key,
                        displayed_request,
                        result,
                        timestamp_handle,
                        refresh_status,
                    },
                );
            });
        });
    } else {
        s.loading = false;
        s.status = "Engine unavailable".into();
        s.set_connection_status(ConnectionStatus::Failed);
        s.table_load_started_at = None;
        s.table_load_elapsed_secs = 0;
        navigation_host::page_failed(s, &tab_id, &profile, &database, &table);
        s.browse_refresh.complete_current();
    }
}

type PreparedBrowseDiff = (
    Arc<snapshot_diff::DiffPage>,
    Option<Arc<snapshot_diff::DiffPage>>,
    Option<Arc<snapshot_diff::SnapshotDiff>>,
);
type PageResult = Result<
    (
        grid::PreparedGridPage,
        bool,
        bool,
        u32,
        u64,
        Option<PreparedBrowseDiff>,
        Option<Vec<PrimaryKeyValueInput>>,
    ),
    String,
>;

struct PageCompletion {
    profile: String,
    database: String,
    table: String,
    tab_id: String,
    session_id: String,
    generation: u64,
    key: String,
    presentation_key: String,
    displayed_request: TableBrowseInput,
    result: PageResult,
    timestamp_handle: rune::AppHandle<State>,
    refresh_status: Option<String>,
}

/// Reveal the full filter editor and put the caret in its selected row.
fn expand_filter_editor(s: &mut State) {
    s.filter_editor_expanded = true;
    s.filter_editor.focus_selected_row();
}

/// Jump straight into the first filter row's value, wherever focus was.
fn focus_first_filter_value(s: &mut State) {
    s.filter_editor_expanded = true;
    s.filter_editor.focus_first_value();
}

/// Drop every applied filter, reseed the default row and refetch.
fn clear_filter_editor(s: &mut State) {
    s.browse.filters.clear();
    s.filter_editor
        .install_applied(&s.grid.column_metadata(), &[]);
    s.browse.filter_draft = s.filter_editor.draft_rows();
    s.filter_value.replace_text("");
    s.filter_column = None;
    // Clearing keeps the editor on screen with its reseeded default row.
    s.filter_editor_expanded = true;
    s.browse.offset = 0;
    if s.table.is_some() {
        request_filter_page(s);
    }
}

/// A fresh page install focuses the selected filter value, as Swift does on a
/// fresh tab, cached context switch or same-tab table change. Same-table
/// refreshes and any other focused text surface keep their own focus.
fn focus_filter_after_page_install(s: &mut State) {
    if !s.filter_editor_expanded
        || any_overlay_open(s)
        || s.grid_find_visible
        || s.query_find_visible
        || s.table_search.focused
        || s.database_search.focused
        || s.query_model.editor.focused
        || s.inspector_filter.focused
        || s.query_inspector_filter.focused
        || filter_editor_focused(s)
    {
        return;
    }
    s.filter_editor.focus_selected_row();
}

fn complete_table_page(s: &mut State, completion: PageCompletion) {
    let PageCompletion {
        profile,
        database,
        table,
        tab_id,
        session_id,
        generation,
        key,
        presentation_key,
        displayed_request,
        result,
        timestamp_handle,
        refresh_status,
    } = completion;
    let is_auto_refresh = s.auto_refresh_pending == Some(generation);
    if is_auto_refresh {
        s.auto_refresh_pending = None;
    }
    if page_completion_is_current(
        s,
        &profile,
        &database,
        &table,
        &tab_id,
        &session_id,
        generation,
    ) {
        match result {
            Ok((
                prepared,
                has_primary_key,
                has_more,
                row_count,
                page_offset,
                prepared_diff,
                next_primary_key,
            )) => {
                // The page belongs to the current navigation context and the
                // active tab. Any earlier navigation that set the context
                // without a full navigation_changed must be reconciled before
                // the grid becomes live, or cell actions on this page expire.
                tabs_host::sync_active_identity(s);
                navigation_host::page_installed(s, &tab_id, &profile, &database, &table);
                if !is_auto_refresh {
                    reset_row_detail_state(s);
                }
                let same_table = s.grid_key.as_deref() == Some(key.as_str());
                install_grid_page(&mut s.grid, &key, same_table, prepared, has_primary_key);
                s.installed_page_revision = s.browse_retained.revision(&key);
                let to_sort_dir = |direction: &TableSortDirection| match direction {
                    TableSortDirection::Ascending => SortDir::Ascending,
                    TableSortDirection::Descending => SortDir::Descending,
                };
                let sort_keys = s
                    .browse
                    .sort
                    .iter()
                    .chain(s.browse.secondary_sorts.iter())
                    .map(|key| (key.column.clone(), to_sort_dir(&key.direction)))
                    .collect();
                s.grid.set_database_sort_keys(sort_keys);
                clear_local_sort(s);
                if let Some((page, compared_to, visible)) = prepared_diff {
                    install_browse_diff_prepared(
                        s,
                        presentation_key.clone(),
                        page,
                        compared_to,
                        visible,
                    );
                } else {
                    s.browse_presentation.forget_baseline(&presentation_key);
                }
                if !same_table {
                    for (index, column) in s.grid.column_metadata().iter().enumerate() {
                        if let Some(width) = s
                            .browse
                            .widths
                            .iter()
                            .find(|(name, _)| name == &column.name)
                            .map(|(_, width)| *width)
                        {
                            if let Some(id) = s.grid.column_identity_at(index).map(str::to_owned) {
                                s.grid.table_state_mut().set_column_width(id, width);
                            }
                        }
                    }
                    if let Some(selected) = &s.browse.selected_row {
                        if (0..s.grid.row_count())
                            .any(|index| s.grid.row_identity_at(index) == Some(selected.as_str()))
                        {
                            s.grid.table_state_mut().select(selected.clone());
                        }
                    }
                    if let Some(inspected) = s.browse.inspected_row.clone() {
                        if let Some(index) = (0..s.grid.row_count()).find(|index| {
                            s.grid.row_identity_at(*index) == Some(inspected.as_str())
                        }) {
                            s.inspector = grid::inspector::inspect_row(&s.grid, index);
                        }
                    }
                }
                s.grid.set_find_query(s.grid_find_text.text.clone());
                s.grid_key = Some(key.clone());
                let filter_context_changed = s.filter_editor_key.as_deref() != Some(key.as_str());
                if filter_context_changed {
                    let columns = s.grid.column_metadata();
                    s.filter_editor
                        .restore(&columns, &s.browse.filters, &s.browse.filter_draft);
                    s.filter_editor_key = Some(key.clone());
                }
                s.has_page = true;
                s.retained_data_error = None;
                s.retained_page_status = None;
                s.set_connection_status(ConnectionStatus::Connected);
                // An empty page has nothing to page forward from, even when a
                // connector reports a continuation cursor.
                s.grid_has_more = has_more && row_count > 0;
                s.browse.offset = page_offset;
                s.browse.keyset_cursor = next_primary_key;
                s.current_view_sql_generation = s.current_view_sql_generation.wrapping_add(1);
                s.displayed_browse_request = Some(DisplayedBrowseRequest {
                    context: SelectedExportContext::capture(s),
                    input: TableBrowseInput {
                        offset: page_offset,
                        ..displayed_request
                    },
                });
                s.status = refresh_status.unwrap_or_else(|| {
                    if row_count == 0 {
                        "No rows on this page".into()
                    } else {
                        format!(
                            "Rows {}–{} loaded",
                            page_offset + 1,
                            page_offset + u64::from(row_count)
                        )
                    }
                });
                s.loading = false;
                s.browse.filter_loading = false;
                s.table_load_started_at = None;
                s.table_load_elapsed_secs = 0;
                s.page_loaded_at = Some(browse_refresh_host::monotonic_now());
                s.page_freshness_label = freshness_label_for(Duration::ZERO);
                navigation_host::apply_pending_scratchpad_return(
                    s,
                    &tab_id,
                    &session_id,
                    &profile,
                    &database,
                    &table,
                    generation,
                );
                if take_pending_recent_visit(s, &profile, &database, &table) {
                    startup_host::record_recent_visited_table(s, &profile, &database, &table);
                }
                browse_refresh_host::install_estimate(s);
                queue_timestamp_reformat(s, timestamp_handle.clone());
                if filter_context_changed || !same_table {
                    focus_filter_after_page_install(s);
                }
            }
            Err(e) => {
                navigation_host::page_failed(s, &tab_id, &profile, &database, &table);
                take_pending_recent_visit(s, &profile, &database, &table);
                if is_connection_failure(&e) {
                    s.set_connection_status(ConnectionStatus::Failed);
                }
                s.status = if is_auto_refresh {
                    s.retained_page_status
                        .clone()
                        .unwrap_or_else(|| "Refresh failed; showing last loaded page".into())
                } else {
                    "Browse failed".into()
                };
                if s.has_page {
                    s.retained_data_error = Some(e.clone());
                }
                s.error = Some(e);
                s.loading = false;
                if is_auto_refresh {
                    toast_refresh_failed(s);
                }
                s.browse.filter_loading = false;
                s.table_load_started_at = None;
                s.table_load_elapsed_secs = 0;
            }
        }
        s.browse_refresh.complete_current();
    }
}

fn prepare_browse_diff(
    page: snapshot_diff::DiffPage,
    baseline: Option<Arc<snapshot_diff::DiffPage>>,
    refresh: bool,
) -> PreparedBrowseDiff {
    let visible = baseline
        .as_deref()
        .filter(|_| refresh)
        .and_then(|previous| snapshot_diff::diff(previous, &page))
        .map(Arc::new);
    (Arc::new(page), baseline, visible)
}

fn install_browse_diff_prepared(
    state: &mut State,
    presentation_key: String,
    page: Arc<snapshot_diff::DiffPage>,
    compared_to: Option<Arc<snapshot_diff::DiffPage>>,
    visible: Option<Arc<snapshot_diff::SnapshotDiff>>,
) {
    let visible =
        state
            .browse_presentation
            .install_prepared(presentation_key, page, compared_to, visible);
    state.grid.install_diff(visible);
}

#[cfg(test)]
fn install_browse_diff(
    state: &mut State,
    presentation_key: String,
    page: Option<snapshot_diff::DiffPage>,
) {
    if let Some(page) = page {
        let compared_to = state
            .browse_presentation
            .comparison_baseline(&presentation_key);
        let visible = compared_to
            .as_deref()
            .and_then(|previous| snapshot_diff::diff(previous, &page))
            .map(Arc::new);
        install_browse_diff_prepared(
            state,
            presentation_key,
            Arc::new(page),
            compared_to,
            visible,
        );
    }
}

fn clear_browse_diff(state: &mut State, presentation_key: &str) {
    state.browse_presentation.controls_changed(presentation_key);
    state.grid.reset_diff();
}

fn grid_table_key(profile: &str, database: &str, table: &str) -> String {
    format!(
        "{}:{profile}{}:{database}{}:{table}",
        profile.len(),
        database.len(),
        table.len()
    )
}

fn request_table_sort(s: &mut State, column: &str, direction: SortDir, _tx: &mut Tx) {
    if s.browse.local_sort_enabled {
        let sort = TableSortInput {
            column: column.to_owned(),
            direction: match direction {
                SortDir::Ascending => TableSortDirection::Ascending,
                SortDir::Descending => TableSortDirection::Descending,
            },
        };
        s.browse.local_sort = Some(sort);
        if let (Some(profile), Some(database), Some(table)) = (&s.profile, &s.database, &s.table) {
            let key = tabs_host::contextual_ui_key(s, profile, database, table);
            clear_browse_diff(s, &key);
        }
        schedule_local_sort(s, column, direction);
        if let (Some(profile), Some(database), Some(table)) = (&s.profile, &s.database, &s.table) {
            s.ui_sessions.save(
                tabs_host::contextual_ui_key(s, profile, database, table),
                s.browse.clone(),
            );
        }
        return;
    }
    // A new primary replaces the whole in-memory priority list. Only the
    // primary is durable (F-025); secondary keys never reach that preference.
    s.browse.secondary_sorts.clear();
    s.browse.sort = Some(TableSortInput {
        column: column.to_owned(),
        direction: match direction {
            SortDir::Ascending => TableSortDirection::Ascending,
            SortDir::Descending => TableSortDirection::Descending,
        },
    });
    s.browse.offset = 0;
    persist_browse_preference(s);
    request_table_page(s, false, s.browse.sort.clone());
}

/// Appends (or retargets) one secondary server sort key. The list is strictly
/// process-lifetime per-tab state; nothing here calls the durable preference
/// writer, so a relaunch restores only the primary database sort.
fn request_secondary_table_sort(s: &mut State, column: &str, direction: SortDir, _tx: &mut Tx) {
    if s.browse.local_sort_enabled {
        return;
    }
    let direction = match direction {
        SortDir::Ascending => TableSortDirection::Ascending,
        SortDir::Descending => TableSortDirection::Descending,
    };
    if let Some(existing) = s
        .browse
        .secondary_sorts
        .iter_mut()
        .find(|sort| sort.column == column)
    {
        existing.direction = direction;
    } else {
        s.browse.secondary_sorts.push(TableSortInput {
            column: column.to_owned(),
            direction,
        });
    }
    s.browse.offset = 0;
    request_table_page(s, false, s.browse.sort.clone());
}

fn header_menu_sort(
    s: &mut State,
    column: &str,
    scope: grid::HeaderSortScope,
    direction: SortDir,
    tx: &mut Tx,
) {
    match scope {
        grid::HeaderSortScope::Database => {
            clear_local_sort(s);
            request_table_sort(s, column, direction, tx);
        }
        grid::HeaderSortScope::SecondaryDatabase => {
            clear_local_sort(s);
            request_secondary_table_sort(s, column, direction, tx);
        }
        grid::HeaderSortScope::CurrentPage => {
            if s.grid.local_sort_source(column, direction).is_none() {
                return;
            }
            s.browse.local_sort_enabled = true;
            s.grid.set_local_sort_enabled(true);
            request_table_sort(s, column, direction, tx);
        }
        grid::HeaderSortScope::Clear => clear_table_sort(s),
    }
}

fn clear_table_sort(s: &mut State) {
    if s.browse.local_sort.is_some() {
        clear_local_sort(s);
        if let (Some(profile), Some(database), Some(table)) = (&s.profile, &s.database, &s.table) {
            let key = tabs_host::contextual_ui_key(s, profile, database, table);
            clear_browse_diff(s, &key);
            s.ui_sessions.save(key, s.browse.clone());
        } else {
            s.grid.reset_diff();
        }
        return;
    }
    if s.browse.sort.is_some() || !s.browse.secondary_sorts.is_empty() {
        s.browse.sort = None;
        s.browse.secondary_sorts.clear();
        s.browse.offset = 0;
        clear_local_sort(s);
        persist_browse_preference(s);
        request_table_page(s, false, None);
    }
}

/// A fresh server page replaces the sorted rows, so any page-local order is
/// stale. Drop the descriptor and the flag together and invalidate in-flight
/// sort workers before the replacement page is displayed.
fn clear_local_sort(s: &mut State) {
    s.browse.local_sort = None;
    s.browse.local_sort_enabled = false;
    next_generation(&mut s.local_sort_generation);
    s.grid.set_local_sort_enabled(false);
}

fn schedule_local_sort(s: &mut State, column: &str, direction: SortDir) {
    let Some(source) = s.grid.local_sort_source(column, direction) else {
        return;
    };
    let table_key = s.grid.table_key().to_owned();
    let page_generation = s.page_generation;
    let generation = next_generation(&mut s.local_sort_generation);
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    std::thread::spawn(move || {
        let prepared = grid::prepare_local_sort(source);
        handle.update(move |state, _| {
            if state.local_sort_generation == generation
                && state.page_generation == page_generation
                && state.grid.table_key() == table_key
            {
                state.grid.install_local_sort_result(prepared);
            }
        });
    });
}

/// A header click on SQL results sorts the installed page only. The query is
/// never re-run to change the order returned by the database.
fn query_grid_sort(s: &mut State, column: &str, direction: SortDir, _tx: &mut Tx) {
    schedule_query_local_sort(s, column, direction);
}

/// Right-click header menu for SQL results. Database scope is refused: it
/// would change the SQL result, which the console treats as read-only.
fn query_header_menu_sort(
    s: &mut State,
    column: &str,
    scope: grid::HeaderSortScope,
    direction: SortDir,
    _tx: &mut Tx,
) {
    if !query::query_view::query_sort_scope_allows(scope) {
        return;
    }
    match scope {
        grid::HeaderSortScope::Database | grid::HeaderSortScope::SecondaryDatabase => {}
        grid::HeaderSortScope::CurrentPage => schedule_query_local_sort(s, column, direction),
        grid::HeaderSortScope::Clear => clear_query_sort(s),
    }
}

fn schedule_query_local_sort(s: &mut State, column: &str, direction: SortDir) {
    let Some(source) = s.query_grid.local_sort_source(column, direction) else {
        return;
    };
    let table_key = source.table_key.clone();
    let query_generation = s.query_generation;
    let generation = next_generation(&mut s.query_local_sort_generation);
    s.query_local_sort = Some(TableSortInput {
        column: column.to_owned(),
        direction: match direction {
            SortDir::Ascending => TableSortDirection::Ascending,
            SortDir::Descending => TableSortDirection::Descending,
        },
    });
    s.query_grid.set_local_sort_enabled(true);
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        return;
    };
    std::thread::spawn(move || {
        let prepared = grid::prepare_local_sort(source);
        handle.update(move |state, _| {
            install_query_local_sort(state, prepared, &table_key, query_generation, generation);
        });
    });
}

/// A page-local order must never outlive the result it was derived from.
fn install_query_local_sort(
    s: &mut State,
    prepared: Option<(String, String, SortDir, Vec<usize>)>,
    table_key: &str,
    query_generation: u64,
    generation: u64,
) -> bool {
    if s.query_generation != query_generation
        || s.query_local_sort_generation != generation
        || s.query_grid.table_key() != table_key
    {
        return false;
    }
    s.query_grid.install_local_sort_result(prepared)
}

fn clear_query_sort(s: &mut State) {
    if s.query_local_sort.is_none() && !s.query_grid.local_sort_enabled() {
        return;
    }
    s.query_local_sort = None;
    next_generation(&mut s.query_local_sort_generation);
    s.query_grid.set_local_sort_enabled(false);
}

fn select_page_size(s: &mut State, value: &str, _tx: &mut Tx) {
    s.page_size_select_open = false;
    s.browse.page_size = match value {
        "50" => BrowsePageSize::Fifty,
        "100" => BrowsePageSize::OneHundred,
        "200" => BrowsePageSize::TwoHundred,
        _ => BrowsePageSize::TwentyFive,
    };
    s.browse.offset = 0;
    if s.table.is_some() {
        request_table_page(s, false, None);
    }
}

/// Title and explanation for a loaded page with no rows. Filters win over the
/// offset: a filtered page that is also past the end is best explained by the
/// filters the person can clear.
fn empty_browse_copy(filter_count: usize, offset: u64) -> (String, String) {
    if filter_count > 0 {
        (
            format!(
                "No rows match {} filter{}",
                filter_count,
                if filter_count == 1 { "" } else { "s" }
            ),
            "Change or clear the filters, then refresh to try again.".to_owned(),
        )
    } else if offset > 0 {
        (
            "Nothing on this page".to_owned(),
            format!(
                "This page starts at row {} and the table ends before it.",
                offset + 1
            ),
        )
    } else {
        (
            "This table has no rows".to_owned(),
            "Nothing has been written to this table yet. Refresh to check again.".to_owned(),
        )
    }
}

fn first_page(s: &mut State) {
    s.browse.offset = 0;
    if s.table.is_some() {
        request_table_page(s, false, None);
    }
}

fn previous_page(s: &mut State) {
    s.browse.offset = s.browse.offset.saturating_sub(s.browse.page_size_value());
    if s.table.is_some() {
        request_table_page(s, false, None);
    }
}

/// Opt-Cmd-C copies the value under the column cursor, leaving Cmd-C for
/// selected rows. Falls back to the hovered cell when no cursor is engaged.
fn copy_grid_cursor_cell(s: &mut State, tx: &mut Tx) {
    let target = s
        .grid
        .cursor_cell_target()
        .or_else(|| s.grid.hovered_cell_target());
    let Some(target) = target else {
        s.error = Some("Move the column cursor onto a cell to copy it".into());
        return;
    };
    cell_menu_host::dispatch(s, target, grid::cell_menu::CellMenuIntent::CopyValue, tx);
}

fn copy_grid_selection(s: &mut State, tx: &mut Tx) {
    match grid::GridStateAccess::grid_state(s).selected_rows_pasteboard_forms() {
        Ok(forms) => {
            let needs_fallback = if s.clipboard_mode == ClipboardMode::System {
                match clipboard_pasteboard::write_system_pasteboard(&forms) {
                    Ok(()) => false,
                    Err(_) => {
                        // The write returns only after its main-queue commit was
                        // acknowledged or the ownership token was revoked, so a
                        // late commit cannot overwrite this single-type copy.
                        true
                    }
                }
            } else {
                true
            };
            if needs_fallback {
                tx.copy(forms.string);
            }
            s.status = "Selected rows copied".into();
            s.error = None;
            toast_copy_done(s, "Rows copied");
        }
        Err(grid::ExportError::EmptySelection) => {
            s.error = Some("Select one or more rows to copy".into());
        }
        Err(grid::ExportError::TruncatedPreview) => {
            if !full_value_copy::begin(s, full_value_copy::Request::Selection) {
                s.error = Some("Copy blocked: selected rows contain truncated values".into());
            }
        }
        Err(_) => s.error = Some("Selected rows could not be copied".into()),
    }
}

/// Copies the selected rows in one typed format. A truncated preview loads its
/// complete value first instead of refusing the copy.
fn copy_selection_as(s: &mut State, format: grid::TypedExportFormat, tx: &mut Tx) {
    let table = s.grid.table_key().to_owned();
    match s
        .grid
        .selected_rows_typed(&table, format, &grid::ExportOptions::default())
    {
        Ok(text) => {
            tx.copy(text);
            s.status = format!("Selected rows copied as {}", typed_format_label(format));
            s.error = None;
            toast_copy_done(s, "Rows copied");
        }
        Err(grid::ExportError::EmptySelection) => {
            s.error = Some("Select one or more rows to copy".into());
        }
        Err(grid::ExportError::TruncatedPreview) => {
            if !full_value_copy::begin(s, full_value_copy::Request::Typed(format)) {
                s.error = Some("Copy blocked: selected rows contain truncated values".into());
            }
        }
        Err(_) => s.error = Some("Selected rows could not be copied".into()),
    }
}

fn typed_format_label(format: grid::TypedExportFormat) -> &'static str {
    match format {
        grid::TypedExportFormat::Csv => "CSV",
        grid::TypedExportFormat::Json => "JSON",
        grid::TypedExportFormat::JsonLines => "JSON Lines",
        grid::TypedExportFormat::InsertSql => "SQL INSERT",
        grid::TypedExportFormat::Markdown => "Markdown",
    }
}

fn inspect_grid_row(s: &mut State, row: usize, _tx: &mut Tx) {
    s.inspector = grid::inspector::inspect_row(&s.grid, row);
}

/// Space / ⌘I toggle the browse row-detail inspector for the selected row.
fn toggle_row_inspector(s: &mut State) {
    if s.inspector.is_some() {
        s.inspector = None;
        s.inspector_filter.replace_text(String::new());
        return;
    }
    if let Some(row) = s.grid.selected_row_indices().first().copied() {
        s.inspector = grid::inspector::inspect_row(&s.grid, row);
    }
}

fn select_grid_row(s: &mut State, row: usize, tx: &mut Tx) {
    s.grid.remember_hovered_cell_for_row(row);
    if tx.mods().alt {
        if let Some(target) = s.grid.hovered_cell_target() {
            cell_menu_host::dispatch(
                s,
                target,
                grid::cell_menu::CellMenuIntent::Filter(filter_editor::FilterOperator::Equal),
                tx,
            );
            return;
        }
    }
    s.inspector = grid::inspector::inspect_row(&s.grid, row);
}

fn dismiss_cell_editor_modal(state: &mut State) {
    if let Some(editor) = state.cell_editor.as_mut() {
        if editor.confirmation.take().is_some() {
            return;
        }
    }
    cell_editor_view::CellEditorHost::close_cell_editor(state);
}

fn dismiss_row_delete_modal(state: &mut State) {
    row_delete_host::cancel(state);
}

fn open_query_find(s: &mut State) {
    s.query_find_generation = s.query_generation;
    s.query_find_text
        .replace_text(s.query_grid.find_query().to_owned());
    s.query_find_visible = true;
    s.query_find_text.focused = true;
}

fn close_query_find(s: &mut State, tx: Option<&mut Tx>) {
    s.query_find_visible = false;
    s.query_find_text.replace_text(String::new());
    s.query_find_text.focused = false;
    s.query_grid.set_find_query(String::new());
    s.query_find_generation = s.query_generation;
    if let Some(tx) = tx {
        tx.focus("query-grid", false);
    }
}

fn apply_query_find(s: &mut State, query: String) {
    if s.query_generation != s.query_find_generation {
        return;
    }
    s.query_grid.set_find_query(query);
}

/// Cmd-G / Shift-Cmd-G step the open find bar of the browse or SQL results
/// grid. The SQL editor keeps TextEdit's own Cmd-G, so the chord never fires
/// while it owns focus.
fn step_find(state: &mut State, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if !event.mods.cmd || event.mods.alt || event.mods.ctrl || !event.is_command('g') {
        return false;
    }
    let (visible, find_focused) = match state.route {
        Route::Browse => (state.grid_find_visible, state.grid_find_text.focused),
        Route::Sql if !state.query_model.editor.focused => {
            (state.query_find_visible, state.query_find_text.focused)
        }
        _ => return false,
    };
    if !visible {
        return false;
    }
    // Another field in the bar keeps its own Cmd-G.
    if text_input_owns_focus(state, tx) && !find_focused {
        return false;
    }
    let grid = if state.route == Route::Browse {
        &mut state.grid
    } else {
        &mut state.query_grid
    };
    if event.mods.shift {
        grid.find_previous();
    } else {
        grid.find_next();
    }
    grid.reveal_current_find(tx);
    true
}

fn route_escape_with_focus(state: &mut State, tx: &mut Tx) -> bool {
    let focused = tx.focused().map(str::to_owned);
    let focused_key = focused.as_deref();
    // Toast focus is scoped: existing modal/editor/cancel priority wins first.
    if state.toasts.focus_within(focused_key)
        && matches!(
            escape_state(state, focused_key).resolve(),
            escape_routing::Action::None
        )
    {
        return state.toasts.release(tx);
    }
    let handled = route_escape(state, focused_key);
    if handled
        && matches!(
            focused.as_deref(),
            Some("browse-grid-find" | "query-grid-find")
        )
    {
        let grid = if focused.as_deref() == Some("query-grid-find") {
            "query-grid"
        } else {
            "browse-grid"
        };
        tx.focus(grid, false);
    }
    handled
}

/// The filter editor owns the keyboard when any of its value fields or the
/// legacy single-value filter field is focused. Unlike search boxes or the SQL
/// editor, Cmd+R must still apply this text while the user is typing here.
fn filter_editor_focused(s: &State) -> bool {
    s.filter_value.focused
        || s.filter_editor
            .rows
            .iter()
            .any(|row| row.value_edit.focused || row.second_value_edit.focused)
}

fn text_input_owns_focus(s: &State, tx: &Tx) -> bool {
    let focused_key = tx.focused();
    let key_is_text_input = focused_key.is_some_and(|key| {
        matches!(
            key,
            "table-search"
                | "database-search"
                | "browse-grid-find"
                | "query-grid-find"
                | "filter-value"
                | "sql-editor"
                | "row-inspector-filter"
                | "query-inspector-filter"
                | "diagnostics-search"
        ) || key.starts_with("filter-value-")
    });
    key_is_text_input
        || s.table_search.focused
        || s.database_search.focused
        || s.grid_find_text.focused
        || s.query_find_text.focused
        || s.filter_value.focused
        || s.filter_editor
            .rows
            .iter()
            .any(|row| row.value_edit.focused || row.second_value_edit.focused)
        || s.query_model.editor.focused
        || s.query_inspector_filter.focused
        || s.inspector_filter.focused
        || s.diagnostics.search.focused
}

/// SQL console fields outside the editor (find, inspector filter) keep the
/// global Cmd+Return action. The editor has its own handler; unrelated inputs
/// and modals stay excluded by the caller.
fn sql_console_field_focused(s: &State, tx: &Tx) -> bool {
    tx.focused().is_some_and(|key| key.starts_with("query-"))
        || s.query_find_text.focused
        || s.query_inspector_filter.focused
        || s.query_model.editor.focused
}

fn escape_text_input(state: &mut State, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if matches!(event.key, rune::Key::Escape) && !event.mods.cmd && !event.mods.alt {
        return route_escape_with_focus(state, tx);
    }
    // Rune delivers Enter to the focused text input before the global on_key
    // hook. The SQL find field keeps the console's Cmd+Return action, so run
    // the statement here instead of letting the field swallow the chord.
    if state.route == Route::Sql
        && state.query_find_text.focused
        && event.mods.cmd
        && matches!(event.key, rune::Key::Enter)
    {
        run_current_statement_globally(state);
        return true;
    }
    false
}

/// Every root-level modal/overlay that owns the keyboard. Global chords must
/// not fire behind one of these or stack a second surface on top of it. The
/// scratchpad and database dropdown are non-modal floating panels, so they stay
/// out of this set; their own confirmation dialogs are still listed.
fn any_overlay_open(s: &State) -> bool {
    s.cheat_sheet_open
        || s.palette_open
        || s.query_history_open
        || s.compare_open
        || s.export_open
        || s.complete_table_export_ui.open
        || s.cell_editor.is_some()
        || s.pending_tab_close.is_some()
        || s.row_delete_confirmation.is_some()
        || s.row_delete_preview.is_some()
        || s.profile_editor.is_some()
        || s.database_select_open
        || s.scratchpad_ui.clear_confirmation_open
        || s.overview.data_quality.open
        || s.diagnostics.confirmation.is_some()
}

fn filter_picker_open(s: &State) -> bool {
    s.route == Route::Browse
        && s.filter_editor
            .rows
            .iter()
            .any(|row| row.column_open || row.operator_open)
}

/// Row-detail arrows are claimed before Rune's focus traversal: the shell's
/// root element calls this from its own `on_key`. The global `on_key` calls it
/// too for keys that arrive with no focused element. Every text field, search
/// box, modal and the palette keep their own arrows.
fn route_inspector_arrows(
    s: &mut State,
    event: &rune::KeyEvent,
    focused: Option<&str>,
    tx: &mut Tx,
) -> bool {
    use escape_routing::arrow_key_owner;

    if s.route != Route::Browse {
        return false;
    }
    if event.mods.cmd || event.mods.ctrl || event.mods.alt || event.mods.logo {
        return false;
    }
    let delta = match event.key {
        rune::Key::Up => -1,
        rune::Key::Down => 1,
        _ => return false,
    };
    // Only the panel and the grid claim the walk. Elsewhere (the sidebar, the
    // tab strip, the filter bar) Up/Down belong to that surface, not to a
    // panel that merely happens to be open.
    let in_panel = focused.is_some_and(|key| key.starts_with("row-inspector"));
    let in_grid = focused == Some("browse-grid");
    if !in_panel && !in_grid {
        return false;
    }
    if any_overlay_open(s) || text_input_owns_focus(s, tx) {
        return false;
    }
    let owner = arrow_key_owner(&escape_state(s, focused));
    if owner.is_palette_owner() || !owner.is_panel_owner() {
        return false;
    }
    walk_inspector_row(s, delta);
    true
}

/// Global Command-Return runs the statement at the caret, matching Swift's
/// keyboard shortcut on Run even when the results grid owns focus. The editor
/// is the only surface that may run a selection, so collapse any stale
/// selection for this call and restore it afterwards.
fn run_current_statement_globally(s: &mut State) {
    let anchor = s.query_model.editor.anchor;
    let focus = s.query_model.editor.focus;
    s.query_model.editor.set_caret(focus);
    query::query_view::run_selection(s);
    let editor = &mut s.query_model.editor;
    editor.anchor = anchor;
    editor.focus = focus;
}

fn copy_shortcut(s: &mut State, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if let Some(editor) = s.cell_editor.as_mut() {
        if event.is_command('f') {
            cell_editor_view::focus_find(editor);
            return true;
        }
        if event.is_command('c') && cell_editor_view::copy_all_if_unselected(editor, tx) {
            return true;
        }
    }
    let modal_open = any_overlay_open(s);
    let focused = tx.focused().map(str::to_owned);
    if route_inspector_arrows(s, event, focused.as_deref(), tx) {
        return true;
    }
    if step_find(s, event, tx) {
        return true;
    }
    // Shift-Cmd-I jumps from anywhere on the browse surface to the panel's
    // filter, the quickest way to narrow a wide row.
    if !modal_open
        && s.route == Route::Browse
        && s.inspector.is_some()
        && event.mods.cmd
        && event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && event.is_command('i')
    {
        tx.focus("row-inspector-filter", false);
        return true;
    }
    let can_open_sheet = !text_input_owns_focus(s, tx) && !modal_open;
    if cheat_sheet::handle_key(&mut s.cheat_sheet_open, event, can_open_sheet) {
        return true;
    }
    if toast_focus_chord(event) && !modal_open && !text_input_owns_focus(s, tx) {
        if s.toasts.focus_newest(tx.focused().map(str::to_owned)) {
            return true;
        }
    }
    if s.toasts.focus_within(tx.focused()) && !event.mods.cmd && !event.mods.ctrl && !event.mods.alt
    {
        if matches!(event.key, rune::Key::Tab) {
            if s.toasts.cycle(!event.mods.shift) {
                return true;
            }
        }
        if matches!(event.key, rune::Key::Escape) && s.toasts.release(tx) {
            return true;
        }
    }
    if table_sidebar_navigation::on_key(s, event, tx) {
        return true;
    }
    // Diagnostics keys run before the global overlay guard, so keep every
    // presented confirmation (including our own) and text field ahead of them.
    if !modal_open && !text_input_owns_focus(s, tx) && diagnostics_host::on_key(s, event) {
        diagnostics_dispatch::drain(s, tx);
        return true;
    }
    if !event.mods.cmd && !event.mods.alt && matches!(event.key, rune::Key::Escape) {
        if route_escape_with_focus(s, tx) {
            return true;
        }
        if query_cancel_ready(s, tx) {
            query::query_view::stop_running_query(s);
            return true;
        }
    }
    // The Cancel button advertises ⌘. for every control that can hold focus,
    // not only the SQL editor.
    if event.mods.cmd
        && !event.mods.alt
        && !event.mods.shift
        && matches!(event.key, rune::Key::Command('.'))
        && query_cancel_ready(s, tx)
    {
        query::query_view::stop_running_query(s);
        return true;
    }
    if s.route == Route::Browse && !modal_open && !text_input_owns_focus(s, tx) {
        let grid_focused = matches!(tx.focused(), None | Some("browse-grid"));
        let space = !event.mods.cmd
            && !event.mods.ctrl
            && !event.mods.alt
            && !event.mods.shift
            && matches!(&event.key, rune::Key::Text(key) if key == " ")
            && grid_focused;
        let command_i = event.mods.cmd
            && !event.mods.ctrl
            && !event.mods.alt
            && !event.mods.shift
            && event.is_command('i');
        if space || command_i {
            toggle_row_inspector(s);
            return true;
        }
    }
    if event.mods.shift
        && !modal_open
        && (event.is_command('d')
            || (event.mods.cmd
                && matches!(&event.key, rune::Key::Text(key) if key.eq_ignore_ascii_case("d"))))
    {
        open_diagnostics(s, tx);
        diagnostics_dispatch::drain(s, tx);
        return true;
    }
    if event.is_command('k') && !event.mods.shift && !modal_open {
        navigation_host::show_palette(s);
        return true;
    }
    // Cmd-P jumps straight to this database's tables; without one it is the
    // same palette Cmd-K opens.
    if event.is_command('p')
        && !event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && !modal_open
    {
        navigation_host::show_table_palette(s);
        return true;
    }
    if database_chooser_chord(event) && !modal_open {
        if s.profile.is_some() {
            start_view::open_database_chooser(s, tx);
        } else {
            s.status = "Unavailable: select a connection first.".into();
        }
        return true;
    }
    if navigation_host::history_shortcut(event, tx.focused()) {
        let forward = matches!(&event.key, rune::Key::Text(key) if key == "+" || key == "]");
        navigation_host::step_table_history(s, forward);
        return true;
    }
    if event.is_command('n')
        && !event.mods.shift
        && !event.mods.alt
        && !event.mods.ctrl
        && !modal_open
    {
        open_new_profile(s);
        return true;
    }
    if event.is_command('t') && !event.mods.shift && !modal_open {
        s.auto_refresh_pending = None;
        tabs_host::add(s);
        tabs_host::focus_new_surface(s, tx);
        overview::invalidate_overview(s);
        return true;
    }
    if event.is_command('d') && !event.mods.shift && !modal_open {
        s.auto_refresh_pending = None;
        tabs_host::duplicate(s);
        tabs_host::focus_new_surface(s, tx);
        overview::invalidate_overview(s);
        return true;
    }
    if event.is_command('w') && !event.mods.shift && !modal_open {
        s.auto_refresh_pending = None;
        let id = s
            .tabs
            .as_ref()
            .map(|tabs| tabs.active().id.clone())
            .unwrap_or_default();
        tabs_host::close(s, &id, tx);
        overview::invalidate_overview(s);
        return true;
    }
    if event.is_command('r')
        && !event.mods.shift
        && s.route == Route::Browse
        && s.table.is_some()
        && !modal_open
    {
        filter_editor_view::apply_filter_draft(s);
        return true;
    }
    let typing_in_text_input = text_input_owns_focus(s, tx);
    // Slash is free in the browse grid context, so it opens the filter editor.
    if s.route == Route::Browse
        && s.table.is_some()
        && !modal_open
        && !typing_in_text_input
        && !event.mods.cmd
        && !event.mods.ctrl
        && !event.mods.alt
        && matches!(&event.key, rune::Key::Text(key) if key == "/")
    {
        expand_filter_editor(s);
        return true;
    }
    // Shift keeps Cmd-L (table search) intact; the shifted chord edits filters.
    if s.route == Route::Browse
        && s.table.is_some()
        && !modal_open
        && event.mods.shift
        && event.is_command('l')
    {
        expand_filter_editor(s);
        return true;
    }
    // Cmd-Shift-F lands in the first filter value instead of the grid find.
    if s.route == Route::Browse
        && s.table.is_some()
        && !modal_open
        && event.mods.cmd
        && event.mods.shift
        && !event.mods.ctrl
        && !event.mods.alt
        && event.is_command('f')
    {
        focus_first_filter_value(s);
        return true;
    }
    // Cmd-Backspace clears every filter. Inside a filter field it still wins,
    // like Cmd-R applies there; elsewhere typing keeps its text editing.
    if s.route == Route::Browse
        && s.table.is_some()
        && !modal_open
        && event.mods.cmd
        && !event.mods.shift
        && matches!(event.key, rune::Key::Backspace)
        && (!typing_in_text_input || filter_editor_focused(s))
    {
        clear_filter_editor(s);
        return true;
    }
    if s.route == Route::Sql
        && !modal_open
        && (!typing_in_text_input || sql_console_field_focused(s, tx))
        && query::query_view::console_chord(s, event, tx)
    {
        return true;
    }
    if event.is_command('f')
        && !event.mods.shift
        && !modal_open
        && (!typing_in_text_input || (s.route == Route::Sql && sql_console_field_focused(s, tx)))
    {
        match s.route {
            Route::Browse => {
                s.grid_find_visible = true;
                s.grid_find_text.focused = true;
                return true;
            }
            Route::Sql => {
                open_query_find(s);
                return true;
            }
            _ => {}
        }
    }
    // Command-L is the quick path back to the mounted table catalog.
    // Keep it Browse-only so existing route-specific chords remain intact.
    if event.is_command('l')
        && !event.mods.shift
        && s.route == Route::Browse
        && s.database.is_some()
        && !modal_open
        && !filter_picker_open(s)
    {
        s.table_search.focused = true;
        return true;
    }
    // TablePlus-style page navigation; only the table route, never behind a
    // modal or while typing. Shift–Command–Right is the last page the button
    // advertises; plain Command–Right is the next one.
    if s.route == Route::Browse
        && !modal_open
        && !typing_in_text_input
        && s.table.is_some()
        && event.mods.cmd
        && event.mods.shift
        && matches!(event.key, rune::Key::Right)
    {
        last_page(s);
        return true;
    }
    if s.route == Route::Browse
        && !modal_open
        && !typing_in_text_input
        && s.table.is_some()
        && !event.mods.shift
        && ((event.mods.cmd && matches!(event.key, rune::Key::Right)) || event.is_command('→'))
    {
        next_page(s);
        return true;
    }
    if s.route == Route::Browse
        && !modal_open
        && !typing_in_text_input
        && s.table.is_some()
        && ((event.mods.cmd && matches!(event.key, rune::Key::Left)) || event.is_command('←'))
    {
        previous_page(s);
        return true;
    }
    if exact_count_chord(event)
        && s.route == Route::Browse
        && !modal_open
        && (!typing_in_text_input || filter_editor_focused(s))
        && s.table.is_some()
    {
        status_bar::Host::request_exact_count(s, tx);
        return true;
    }
    if !modal_open && route_shortcut(s, event, tx) {
        return true;
    }
    for index in 1..=8usize {
        if event.is_command(char::from(b'0' + index as u8)) && !event.mods.shift && !modal_open {
            if let Some(id) = s
                .tabs
                .as_ref()
                .and_then(|tabs| tabs.tabs().get(index - 1))
                .map(|tab| tab.id.clone())
            {
                s.auto_refresh_pending = None;
                tabs_host::select(s, &id, tx);
                overview::invalidate_overview(s);
            }
            return true;
        }
    }
    if event.mods.ctrl
        && matches!(event.key, rune::Key::Tab)
        && !modal_open
        && !filter_picker_open(s)
    {
        s.auto_refresh_pending = None;
        tabs_host::switch_by_cycle(s, !event.mods.shift, tx);
        overview::invalidate_overview(s);
        return true;
    }
    let scratchpad_shortcut = event.is_command('y') && event.mods.shift && event.mods.cmd
        || event.mods.cmd
            && event.mods.shift
            && matches!(&event.key, rune::Key::Text(key) if key.eq_ignore_ascii_case("y"));
    if scratchpad_shortcut && !modal_open {
        s.scratchpad_open = !s.scratchpad_open;
        return true;
    }
    // Shift–Command–C copies the SQL behind the current browse result. The
    // Copy / export menu advertises it; it is scoped to the grid so text
    // fields keep their own clipboard chords.
    if event.is_command('c')
        && event.mods.shift
        && !event.mods.alt
        && s.route == Route::Browse
        && s.has_page
        && s.profile_editor.is_none()
        && tx.focused() == Some("browse-grid")
    {
        copy_current_view_sql(s, tx);
        return true;
    }
    if event.mods.alt
        && event.is_command('c')
        && !event.mods.shift
        && ((s.route == Route::Browse && s.has_page)
            || (s.route == Route::Sql && s.query_grid.row_count() > 0))
        && s.profile_editor.is_none()
        && tx.focused()
            == Some(if s.route == Route::Sql {
                "query-grid"
            } else {
                "browse-grid"
            })
    {
        copy_grid_cursor_cell(s, tx);
        return true;
    }
    if event.is_command('c')
        && !event.mods.shift
        && !event.mods.alt
        && ((s.route == Route::Browse && s.has_page)
            || (s.route == Route::Sql && s.query_grid.row_count() > 0))
        && s.profile_editor.is_none()
        // The host gives the mounted table its stable semantic key here. The
        // underlying grid identity is for row/session data, not Rune focus.
        && tx.focused() == Some(if s.route == Route::Sql { "query-grid" } else { "browse-grid" })
    {
        copy_grid_selection(s, tx);
        true
    } else {
        false
    }
}

fn escape_state(state: &State, focused: Option<&str>) -> escape_routing::State {
    escape_routing::State {
        alert_presented: state.diagnostics.confirmation.is_some(),
        write_confirmation_presented: state
            .cell_editor
            .as_ref()
            .is_some_and(|editor| editor.confirmation.is_some()),
        profile_editor_presented: state.profile_editor.is_some(),
        database_chooser_presented: state.database_select_open,
        command_palette_presented: state.palette_open,
        cell_inspector_presented: state.query_inspector.is_some(),
        sql_completion_presented: state.route == Route::Sql
            && query::query_completion::completion_visible(state),
        grid_find_presented: state.grid_find_visible
            || state.grid_find_text.focused
            || state.query_find_visible
            || state.query_find_text.focused,
        scratchpad_clear_confirmation_open: state.scratchpad_ui.clear_confirmation_open,
        scratchpad_presented: state.scratchpad_open,
        row_detail_presented: state.inspector.is_some(),
        row_detail_column_filter: state.inspector_filter.text.clone(),
        table_search_text: state.table_search.text.clone(),
        table_search_focused: state.table_search.focused
            || matches!(focused, Some("table-search" | "table-sidebar-list")),
    }
}

/// A running SQL query can be stopped from anywhere in the console, but only
/// while no app layer above it owns the key.
fn query_cancel_ready(state: &State, tx: &Tx) -> bool {
    state.route == Route::Sql
        && matches!(
            state.query_model.controller.state(),
            query::QueryConsoleState::Running { .. }
        )
        && !any_overlay_open(state)
        && !state.overview.data_quality.open
        && !state.compare_open
        && state.diagnostics.confirmation.is_none()
        && escape_state(state, tx.focused()).topmost_layer().is_none()
}

fn route_escape(state: &mut State, focused: Option<&str>) -> bool {
    use escape_routing::Action;

    // A presented alert owns Escape; no layer beneath it may consume the key.
    if state.diagnostics.confirmation.is_some() {
        return false;
    }
    if state.overview.data_quality.open {
        overview::data_quality::close(state);
        return true;
    }
    if state.compare_open {
        overview::cross_tenant_compare::close(state);
        return true;
    }

    // Rune dialogs and its native popup/menu key paths own Escape. In
    // particular, a diagnostics confirmation must not close a layer behind it.
    let decision = escape_state(state, focused).resolve();

    match decision {
        Action::None => false,
        Action::CancelWrite => {
            if let Some(editor) = state.cell_editor.as_mut() {
                editor.confirmation = None;
            }
            true
        }
        Action::DismissProfileEditor => {
            state.profile_editor = None;
            next_generation(&mut state.profile_editor_session_id);
            true
        }
        Action::DismissDatabaseChooser => {
            state.database_select_open = false;
            state.database_chooser_highlight = None;
            true
        }
        Action::DismissCommandPalette => {
            command_palette_view::CommandPaletteHost::palette_dismiss(state);
            true
        }
        // The SQL results row inspector is an app-owned layer reached through
        // this routing slot; cell value editing itself stays with Rune's modal.
        Action::DismissCellInspector => {
            query::query_view::close_query_inspector(state);
            true
        }
        Action::DismissSqlCompletion => {
            query::query_completion::dismiss_completion(state);
            true
        }
        Action::CloseGridFind => {
            if state.route == Route::Sql || (state.query_find_visible && !state.grid_find_visible) {
                close_query_find(state, None);
            } else {
                state.grid_find_visible = false;
                state.grid_find_text.replace_text(String::new());
                state.grid_find_text.focused = false;
                state.grid.set_find_query(String::new());
            }
            true
        }
        Action::CancelScratchpadClear => {
            state.scratchpad_ui.clear_confirmation_open = false;
            true
        }
        Action::HideScratchpad => {
            state.scratchpad_open = false;
            true
        }
        Action::ClearRowDetailColumnFilter => {
            state.inspector_filter.replace_text(String::new());
            true
        }
        Action::CloseRowDetail => {
            state.inspector = None;
            true
        }
        Action::ClearTableSearch => {
            state.table_search.replace_text(String::new());
            state.table_sidebar_highlight = None;
            true
        }
        Action::ClearTableHighlight => {
            state.table_sidebar_highlight = None;
            true
        }
    }
}

fn open_diagnostics(s: &mut State, tx: &mut Tx) {
    if s.route == Route::Diagnostics {
        s.diagnostics.close();
        change_route(s, Route::Browse, tx);
        return;
    }
    change_route(s, Route::Diagnostics, tx);
    s.diagnostics.open();
    diagnostics_dispatch::refresh_plan_lab_context(s);
}

fn next_page(s: &mut State) {
    s.browse.offset = s.browse.offset.saturating_add(s.browse.page_size_value());
    s.browse.fetch_mode = if s.browse.sort.is_none() {
        browse::PageFetchMode::Keyset
    } else {
        browse::PageFetchMode::Offset
    };
    if s.table.is_some() {
        request_table_page(s, false, None);
    }
}

/// Offset of the final page for a known total: the last page always starts on
/// a page-size boundary so it is reachable with the same offset fetch.
fn last_page_offset(page_size: u64, total: u64) -> u64 {
    if page_size == 0 {
        return 0;
    }
    total.saturating_sub(1) / page_size * page_size
}

fn last_page(s: &mut State) {
    let row_count_host::RowCountState::Available(total) =
        row_count_host::Host::row_count_host(s).state()
    else {
        return;
    };
    s.browse.offset = last_page_offset(s.browse.page_size_value(), total.value);
    s.browse.fetch_mode = if s.browse.sort.is_none() {
        browse::PageFetchMode::Keyset
    } else {
        browse::PageFetchMode::Offset
    };
    if s.table.is_some() {
        request_table_page(s, false, None);
    }
}

fn stop_page_load(s: &mut State) {
    if s.loading || s.browse.filter_loading {
        next_generation(&mut s.page_generation);
        s.loading = false;
        s.browse.filter_loading = false;
        s.status = "Stopped waiting · request may finish in the engine".into();
        s.table_load_started_at = None;
        s.table_load_elapsed_secs = 0;
        // The abandoned request will never post its completion, so release both
        // the auto-refresh ticket it owns and the pending flag it carries;
        // otherwise every later tick stays InFlight and a stale completion
        // could still claim an auto-refresh failure.
        s.auto_refresh_pending = None;
        s.browse_refresh.complete_current();
        s.row_count.cancel_exact();
        if let (Some(profile), Some(database), Some(table)) =
            (s.profile.clone(), s.database.clone(), s.table.clone())
        {
            take_pending_recent_visit(s, &profile, &database, &table);
        }
    }
}

/// Slow-load escape: abandon the in-flight page request, clear every applied
/// filter (and its editor drafts), then reload the first page unfiltered. The
/// refresh flag keeps the no-filters reload distinct from the filter-driven
/// request that may still be running in the engine.
fn cancel_and_load_without_filters(s: &mut State) {
    if s.loading {
        stop_page_load(s);
    }
    s.browse.filters.clear();
    s.filter_editor
        .install_applied(&s.grid.column_metadata(), &[]);
    s.browse.filter_draft = s.filter_editor.draft_rows();
    s.filter_value.replace_text("");
    s.filter_column = None;
    s.browse.sort = None;
    s.browse.offset = 0;
    s.status = "Stopped · reloading without filters".into();
    if s.table.is_some() {
        request_table_page(s, true, None);
    }
}

/// Failure recovery from the load-failed pane: keep the selected table, clear
/// every applied filter (and its editor drafts), then request the first page
/// unfiltered. Unlike the slow-load escape there is no in-flight request to
/// abandon, so no stop status is reported.
fn retry_without_filters(s: &mut State) {
    s.browse.filters.clear();
    s.filter_editor
        .install_applied(&s.grid.column_metadata(), &[]);
    s.browse.filter_draft = s.filter_editor.draft_rows();
    s.filter_value.replace_text("");
    s.filter_column = None;
    s.browse.sort = None;
    s.browse.offset = 0;
    s.error = None;
    s.retained_data_error = None;
    if s.table.is_some() {
        request_table_page(s, true, None);
    }
}

impl browse::BrowseState {
    fn page_size_value(&self) -> u64 {
        match self.page_size {
            BrowsePageSize::TwentyFive => 25,
            BrowsePageSize::Fifty => 50,
            BrowsePageSize::OneHundred => 100,
            BrowsePageSize::TwoHundred => 200,
        }
    }
}

#[cfg(any(debug_assertions, test))]
fn fixture_grid_scene(s: &mut State) {
    let events = [
        "invoice.created",
        "payment.authorized",
        "customer.updated",
        "invoice.sent",
        "payment.captured",
        "subscription.renewed",
        "invoice.paid",
        "payment.refunded",
        "customer.created",
        "invoice.overdue",
        "payment.failed",
        "subscription.cancelled",
    ];
    let states = [
        "queued", "complete", "retry", "waiting", "complete", "queued", "complete", "retry",
        "complete", "waiting", "failed", "complete",
    ];
    let dates = [
        "2026-01-18 09:00:00",
        "2026-01-18 09:00:02",
        "2026-01-18 09:00:05",
        "2026-01-18 09:01:14",
        "2026-01-18 09:03:50",
        "2026-01-18 09:05:21",
        "2026-01-18 09:05:22",
        "2026-01-18 09:08:04",
        "2026-01-18 09:09:45",
        "2026-01-18 09:11:10",
        "2026-01-18 09:12:44",
        "2026-01-18 09:15:00",
    ];
    let columns = vec![
        TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: true,
        },
        TableColumnRecord {
            name: "event".into(),
            data_type: "VARCHAR(128)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "state".into(),
            data_type: "VARCHAR(24)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "created_at".into(),
            data_type: "DATETIME".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "payload".into(),
            data_type: "JSON".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        },
    ];
    let chunk = |kind, int64_values, string_values, truncated_bitmap| ColumnChunk {
        kind,
        null_bitmap: Vec::new(),
        int64_values,
        float64_values: Vec::new(),
        string_values,
        binary_values: Vec::new(),
        truncated_bitmap,
    };
    let payloads = events
        .iter()
        .enumerate()
        .map(|(index, event)| {
            format!(
                "{{\"source\":\"fixture\",\"event\":\"{event}\",\"sequence\":{}}}",
                1001 + index
            )
        })
        .collect::<Vec<_>>();
    let page = TablePageRecord {
        columns: Some(columns),
        column_chunks: vec![
            chunk(
                ColumnKind::SignedInteger,
                (1001..=1012).collect(),
                Vec::new(),
                Vec::new(),
            ),
            chunk(
                ColumnKind::Text,
                Vec::new(),
                events.iter().map(|v| (*v).into()).collect(),
                Vec::new(),
            ),
            chunk(
                ColumnKind::Text,
                Vec::new(),
                states.iter().map(|v| (*v).into()).collect(),
                Vec::new(),
            ),
            chunk(
                ColumnKind::DateTime,
                Vec::new(),
                dates.iter().map(|v| (*v).into()).collect(),
                Vec::new(),
            ),
            chunk(ColumnKind::Json, Vec::new(), payloads, vec![0b0000_0100]),
        ],
        offset: 0,
        page_size: 25,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 12,
        column_count: 5,
        schema_generation: 1,
        effective_sort: None,
    };
    let table_key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
    let prepared = grid::prepare_page(table_key.clone(), &page, None)
        .expect("the local visual fixture is valid");
    s.profiles = vec![ConnectionProfileRecord {
        id: "fixture-profile".into(),
        name: "Fixture connection".into(),
        host: "fixture.invalid".into(),
        port: 3306,
        username: "fixture".into(),
        access_mode: ProfileAccessMode::ReadOnly,
        tls_mode: ProfileTlsMode::Required,
        default_database: Some("fixture_database".into()),
        folder: Some("Synthetic UI fixture".into()),
        engine: ProfileEngine::MySql,
        d1_account_id: None,
    }];
    s.profile = Some("fixture-profile".into());
    s.databases = vec!["fixture_database".into()];
    s.database = Some("fixture_database".into());
    s.tables = vec!["fixture_events".into()];
    s.table = Some("fixture_events".into());
    s.grid.install_page(prepared);
    s.grid_key = Some(table_key.clone());
    let columns = s.grid.column_metadata();
    s.filter_editor
        .restore(&columns, &s.browse.filters, &s.browse.filter_draft);
    // Fixtures that exercise filter controls start with the editor open; the
    // product default is collapsed and the visual captures opt back in.
    s.filter_editor_expanded = true;
    s.filter_editor_key = Some(table_key);
    s.has_page = true;
    s.status = "Fixture · synthetic rows only".into();
    s.loading = false;
    s.error = None;
    if s.tabs.is_none() {
        tabs_host::initialize(s, None);
    }
    tabs_host::navigation_changed(s);
}

#[cfg(any(debug_assertions, test))]
fn fixture_inspector_scene(s: &mut State) {
    fixture_grid_scene(s);
    s.inspector = grid::inspector::inspect_row(&s.grid, 2);
}

#[cfg(any(debug_assertions, test))]
fn fixture_scratchpad_scene(s: &mut State) {
    fixture_null_scratchpad_scene(s);
    navigation_host::capture_cell(s, 2, 2);
    s.scratchpad_open = true;
}

#[cfg(any(debug_assertions, test))]
fn fixture_null_scratchpad_scene(s: &mut State) {
    let columns = vec![
        TableColumnRecord {
            name: "id".into(),
            data_type: "BIGINT".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "event".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: false,
            column_key: "PRI".into(),
            is_auto_increment: false,
        },
        TableColumnRecord {
            name: "note".into(),
            data_type: "TEXT".into(),
            nullable: true,
            column_key: String::new(),
            is_auto_increment: false,
        },
    ];
    let page = TablePageRecord {
        columns: Some(columns),
        column_chunks: vec![
            ColumnChunk {
                kind: ColumnKind::SignedInteger,
                null_bitmap: Vec::new(),
                int64_values: vec![1, 2, 3],
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
            ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![
                    "payment.authorized".into(),
                    "invoice.sent".into(),
                    "invoice.created".into(),
                ],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
            ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: vec![4],
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["captured note".into(), "follow-up".into()],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            },
        ],
        offset: 0,
        page_size: 25,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 3,
        column_count: 3,
        schema_generation: 1,
        effective_sort: None,
    };
    let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
    let prepared =
        grid::prepare_page(key.clone(), &page, None).expect("null fixture page is valid");
    s.profiles = vec![ConnectionProfileRecord {
        id: "fixture-profile".into(),
        name: "Fixture connection".into(),
        host: "fixture.invalid".into(),
        port: 3306,
        username: "fixture".into(),
        access_mode: ProfileAccessMode::ReadOnly,
        tls_mode: ProfileTlsMode::Required,
        default_database: Some("fixture_database".into()),
        folder: None,
        engine: ProfileEngine::MySql,
        d1_account_id: None,
    }];
    s.profile = Some("fixture-profile".into());
    s.databases = vec!["fixture_database".into()];
    s.database = Some("fixture_database".into());
    s.tables = vec!["fixture_events".into()];
    s.table = Some("fixture_events".into());
    s.grid.install_page(prepared);
    s.grid_key = Some(key);
    s.has_page = true;
    s.loading = false;
    s.status = "Synthetic NULL capture fixture".into();
    s.grid_find_text.replace_text("invoice");
    s.grid.set_find_query("invoice".into());
    s.inspector = grid::inspector::inspect_row(&s.grid, 2);
}

#[cfg(any(debug_assertions, test))]
fn fixture_sql_scene(s: &mut State) {
    fixture_grid_scene(s);
    s.route = Route::Sql;
    s.query_model.editor = TextEdit::new("SELECT id, email FROM customers WHERE id = 42;");
    s.query_model.note_editor_changed();
    s.query_model.message = "Synthetic result · no database connection".into();
    let page = TablePageRecord {
        columns: Some(vec![TableColumnRecord {
            name: "email".into(),
            data_type: "VARCHAR(64)".into(),
            nullable: false,
            column_key: String::new(),
            is_auto_increment: false,
        }]),
        column_chunks: vec![ColumnChunk {
            kind: ColumnKind::Text,
            null_bitmap: Vec::new(),
            int64_values: Vec::new(),
            float64_values: Vec::new(),
            string_values: vec!["synthetic@example.test".into()],
            binary_values: Vec::new(),
            truncated_bitmap: Vec::new(),
        }],
        offset: 0,
        page_size: 100,
        has_more: false,
        connection_acquire_ms: 0,
        metadata_ms: 0,
        query_decode_ms: 0,
        pool_reused: false,
        row_count: 1,
        column_count: 1,
        schema_generation: 1,
        effective_sort: None,
    };
    if let Ok(prepared) = grid::prepare_page("synthetic-query", &page, None) {
        s.query_grid.install_page(prepared);
    }
}

#[cfg(any(debug_assertions, test))]
fn fixture_export_scene(s: &mut State) {
    fixture_grid_scene(s);
    if let Some(row) = s.grid.row_identity_at(1).map(str::to_owned) {
        s.grid.table_state_mut().select(row);
    }
    s.export_open = true;
}

#[cfg(any(debug_assertions, test))]
fn fixture_query_export_scene(s: &mut State) {
    fixture_sql_scene(s);
    if let Some(row) = s.query_grid.row_identity_at(0).map(str::to_owned) {
        s.query_grid.table_state_mut().select(row);
    }
    s.export_open = true;
}

#[cfg(any(debug_assertions, test))]
fn fixture_settings_scene(s: &mut State) {
    s.route = Route::Settings;
}

#[cfg(any(debug_assertions, test))]
fn fixture_diagnostics_scene(s: &mut State) {
    *s = State::default();
    s.route = Route::Diagnostics;
    s.diagnostics.open();
    s.diagnostics.model.state = diagnostics::CaptureState::Capturing;
    s.diagnostics.model.reveal_parameters = false;
    s.diagnostics.model.metrics.event_count = 1;
    s.diagnostics.model.metrics.statements = 1;
    s.diagnostics.model.metrics.successes = 1;
    s.diagnostics.model.metrics.p50_us = Some(18_400);
    s.diagnostics.model.metrics.p95_us = Some(18_400);
    s.diagnostics.model.metrics.max_us = Some(18_400);
    s.diagnostics.model.metrics.rows = 12;
    s.diagnostics.model.metrics.columns = 2;
    s.diagnostics.model.metrics.bytes = Some(864);
    s.diagnostics.model.metrics.cache_misses = 1;
    s.diagnostics.model.metrics.explorer_reused = 1;
    s.diagnostics.model.metrics.retained_bytes = 400;
    s.diagnostics.model.events = vec![diagnostics::Event {
        id: 1,
        timestamp_ms: 1_794_147_600_000,
        operation: "execute_query".into(),
        database: Some("fixture_tenant".into()),
        table: Some("orders".into()),
        sql: "SELECT id, status FROM orders WHERE customer_id = ?".into(),
        parameters: vec!["customer-1842".into()],
        outcome: "Success".into(),
        duration_us: 18_400,
        rows: Some(12),
        columns: Some(2),
        bytes: Some(864),
        error: None,
        cache: Some("Miss".into()),
        explorer_reused: Some(true),
    }];
    s.diagnostics.model.select(Some(1));
}

#[cfg(any(debug_assertions, test))]
fn fixture_profile_editor_scene(s: &mut State) {
    fixture_grid_scene(s);
    s.profile_editor_session_id = 1;
    s.profile_editor = Some(profile_editor::ProfileEditorState::new(
        profile_form::ProfileForm {
            id: None,
            name: "Fixture connection".into(),
            host: "database.example.test".into(),
            port: "3306".into(),
            username: "read-only-user".into(),
            password: String::new(),
            replace_saved_password: true,
            access_mode: profile_form::ProfileAccessMode::ReadOnly,
            tls_mode: profile_form::ProfileTlsMode::Required,
            default_database: "fixture_database".into(),
            folder: "Synthetic profiles".into(),
            engine: profile_form::ProfileEngine::MySql,
            d1_account_id: String::new(),
        },
    ));
}

#[cfg(any(debug_assertions, test))]
const APP_SCENES: &[(&str, fn(&mut State))] = &[
    ("fixture-connections", |s| *s = connections::fixture_state()),
    ("fixture-connections-selected", |s| {
        *s = connections::fixture_state();
        s.profile = Some("fixture-profile-01".into());
        s.databases = vec!["example_tenant".into()];
    }),
    ("fixture-overview", |s| {
        fixture_grid_scene(s);
        s.route = Route::Overview;
        s.overview.identity = overview::overview_identity(s);
        s.overview.data = Some(my_dbms_ffi::TableOverviewRecord {
            columns: s.grid.column_metadata().to_vec(),
            indexes: vec![],
            stats: my_dbms_ffi::TableStatsRecord {
                engine: Some("InnoDB".into()),
                collation: Some("utf8mb4_0900_ai_ci".into()),
                comment: Some("Synthetic metadata only".into()),
                estimated_rows: Some(1200),
                data_length: Some(16384),
                index_length: Some(8192),
                created_at: None,
                updated_at: None,
                data_free: Some(0),
                avg_row_length: Some(42),
                row_format: Some("Dynamic".into()),
                charset: Some("utf8mb4".into()),
                auto_increment_next: Some(1201),
            },
        });
    }),
    ("fixture-table-picker", |s| {
        fixture_grid_scene(s);
        s.table = None;
        s.has_page = false;
    }),
    ("fixture-cell-editor", |s| {
        fixture_grid_scene(s);
        cell_host::open(s, 0, 1);
    }),
    ("fixture-grid", fixture_grid_scene),
    ("fixture-command-palette", |s| {
        fixture_grid_scene(s);
        navigation_host::show_palette(s);
    }),
    ("fixture-scratchpad", fixture_scratchpad_scene),
    ("fixture-scratchpad-empty", |s| {
        fixture_grid_scene(s);
        s.scratchpad_open = true;
    }),
    ("fixture-grid-find", |s| {
        fixture_grid_scene(s);
        s.grid_find_text.text = "payment".into();
        s.grid.set_find_query("payment".into());
    }),
    ("fixture-inspector", fixture_inspector_scene),
    ("fixture-export", fixture_export_scene),
    ("fixture-query-export", fixture_query_export_scene),
    ("fixture-profile-editor", fixture_profile_editor_scene),
    ("fixture-sql", fixture_sql_scene),
    ("fixture-settings", fixture_settings_scene),
    ("fixture-diagnostics", fixture_diagnostics_scene),
];

#[cfg(not(any(debug_assertions, test)))]
const APP_SCENES: &[(&str, fn(&mut State))] = &[];

#[derive(Clone, Debug, Eq, PartialEq)]
struct AppKitKey {
    theme_mode: settings::ThemeMode,
    system_dark: bool,
    accent_applied: Option<String>,
}

thread_local! {
    static APP_KIT_CACHE: std::cell::RefCell<Option<(AppKitKey, rune_kit::Kit)>> =
        const { std::cell::RefCell::new(None) };
}

fn app_kit(s: &State, system_dark: bool) -> rune_kit::Kit {
    let theme_mode = s.settings.settings.theme_mode;
    // The accessor is process-wide and can be changed by other hosts, so keep
    // it in sync without rewriting the atomic on every frame.
    if settings_view::appearance::active_theme_mode() != theme_mode {
        settings_view::appearance::set_active_theme_mode(theme_mode);
    }
    let key = AppKitKey {
        theme_mode,
        system_dark,
        accent_applied: s.settings.accent_applied.clone(),
    };
    APP_KIT_CACHE.with(|cache| {
        if let Some((cached_key, kit)) = cache.borrow().as_ref() {
            if *cached_key == key {
                return kit.clone();
            }
        }
        let kit = settings_view::appearance::kit_with_accent(
            &rune_theme_opencode::kit(theme_mode.resolve(system_dark)),
            key.accent_applied.as_deref(),
        );
        *cache.borrow_mut() = Some((key, kit.clone()));
        kit
    })
}

/// `App::on_visibility`: while the window is hidden nothing can be seen, so
/// background polls and toast deadlines stop; showing resumes them without
/// replaying the hidden time as a burst of ticks.
fn window_visibility(state: &mut State, visible: bool, tx: &mut Tx) {
    if visible {
        let hidden = state.window_hidden_since.take();
        browse_refresh_host::set_window_visible(state, true);
        state
            .toasts
            .resume_after_hidden(hidden, browse_refresh_host::monotonic_now());
        browse_refresh_host::schedule_wake(state, tx);
    } else if state.window_hidden_since.is_none() {
        state.window_hidden_since = Some(browse_refresh_host::monotonic_now());
        browse_refresh_host::set_window_visible(state, false);
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let kit = app_kit(s, cx.system_dark());
    cx.help_look(theme::help_look(&kit));
    let mut tab_overlays = Vec::new();
    let base = if s.route == Route::Diagnostics {
        col()
            .w_full()
            .h_full()
            .fill(kit.c.bg_base)
            .child(
                row()
                    .key("diagnostics-navigation")
                    .w_full()
                    .h(36.0)
                    .px(8.0)
                    .center_y()
                    .justify_end()
                    .child(
                        Button::new("Close Diagnostics")
                            .variant(ButtonVariant::Ghost)
                            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                                open_diagnostics(state, tx)
                            })
                            .build(&kit),
                    ),
            )
            .child(
                diagnostics_host::view(s, cx, &kit)
                    .key("diagnostics-workspace")
                    .grow(1.0)
                    .min_h(0.0),
            )
    } else {
        col()
            .key("context-tab-shell")
            .w_full()
            .h_full()
            .child(tabs_view::view(s, cx, &kit, &mut tab_overlays))
            .child(
                tabs_view::with_panel_motion(start_view::view(s, cx), cx.is_reduced_motion())
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0),
            )
    };
    let mut root = rune::el()
        .key("app-mounted-overlays")
        .w_full()
        .h_full()
        .on_key(|state: &mut State, event: &rune::KeyEvent, tx: &mut Tx| {
            let focused = tx.focused().map(str::to_owned);
            route_inspector_arrows(state, event, focused.as_deref(), tx)
        })
        .on_window_focus(|state: &mut State, focused, _| {
            browse_refresh_host::set_window_visible(state, focused);
            if !focused {
                usage_cleanup::request_if_idle(state);
            }
        })
        .child(base);
    for overlay in tab_overlays {
        root = root.child(overlay);
    }
    let root = if s.scratchpad_open {
        let panel = scratchpad_view::view(s, cx, &kit, &mut Vec::new());
        root.child(
            rune::el()
                .key("scratchpad-floating-layer")
                .pin(None, None, Some(16.0), Some(16.0))
                .max_w(340.0)
                .child(panel.w(340.0)),
        )
    } else {
        root
    };
    let root = if s.palette_open {
        root.child(command_palette_view::view(s, cx, &kit).absolute(0.0, 0.0))
    } else {
        root
    };
    let root = if s.route == Route::Sql && s.query_history_open {
        root.child(query::query_view::history_view(s, &kit).absolute(0.0, 0.0))
    } else {
        root
    };
    let root = if s.complete_table_export_ui.open {
        root.child(complete_table_export_dispatch::view(s, cx, &kit).absolute(0.0, 0.0))
    } else {
        root
    };
    let root = if s.compare_open {
        root.child(overview::cross_tenant_compare_view::view(s, cx, &kit).absolute(0.0, 0.0))
    } else {
        root
    };
    let root = if s.overview.data_quality.open {
        root.child(overview::data_quality_view::view(s, &kit).absolute(0.0, 0.0))
    } else {
        root
    };
    let root = if s.profile_editor.is_some() {
        let mut editor_overlays = Vec::new();
        let editor = profile_editor::view(s, &kit, &mut editor_overlays);
        let mut root = root.child(editor.absolute(0.0, 0.0));
        for overlay in editor_overlays {
            root = root.child(overlay);
        }
        root
    } else {
        root
    };
    let root = if let Some(toasts) = toast_host::view(s, &kit, cx.is_reduced_motion()) {
        root.child(toasts)
    } else {
        root
    };
    if let Some(sheet) = cheat_sheet::view(s.cheat_sheet_open, &kit, |st: &mut State| {
        st.cheat_sheet_open = false
    }) {
        root.child(sheet)
    } else {
        root
    }
}

/// The footer's quiet actions want 40% when disabled. A neutral button already
/// paints at 50%, so one extra dim lands on the design's 40% without touching
/// the kit or the enabled state.
fn footer_action(el: El, disabled: bool) -> El {
    if disabled {
        el.dim(theme::size::footer_disabled_dim)
    } else {
        el
    }
}

fn workspace_content(s: &State, cx: &mut Cx<State>, overlays: &mut Vec<El>) -> El {
    let k = app_kit(s, cx.system_dark());
    // Below 1000 px the footer keeps its frequent controls in the row and
    // folds page size, auto-refresh, refresh and Diagnostics into one menu.
    let compact_footer = cx
        .layout_with("start-shell", |rect| rect[2])
        .is_some_and(|width| width < 1000.0);
    let mut content = col()
        .gap(0.0)
        .padding(10.0)
        .h_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0);
    if s.route == Route::Settings {
        content = settings_view::view(s, cx, &k, overlays)
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0);
    } else if s.route == Route::Overview {
        content = overview::view(s, &k).grow(1.0).min_h(0.0);
    } else if s.route == Route::Sql {
        // The results pane keeps at least half the workspace at small window
        // heights, so a short window never leaves the grid a sliver.
        let workspace_height = cx
            .layout_size("sql-workspace")
            .map_or(f32::MAX, |size| size[1]);
        let editor_ceiling =
            (workspace_height * 0.5 - theme::size::splitter).max(theme::size::query_editor_min);
        let editor_height = s
            .query_editor_height
            .clamp(theme::size::query_editor_min, theme::size::query_editor_max)
            .min(editor_ceiling);
        let query_editor = query::query_view::editor_view(s, cx, &k)
            .h(editor_height)
            .min_h(theme::size::query_editor_min)
            .min_w(0.0);
        let split_handle = rune::row()
            .key("sql-results-splitter")
            .h(theme::size::splitter)
            .w_full()
            .center()
            .cursor(Cursor::ResizeRow)
            .fill(k.c.layer_01)
            .help("Drag to resize the SQL editor and results")
            .child(rune::el().w(36.0).h(3.0).radius(2.0).fill(k.c.border_muted))
            .on_drag(move |s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                tx.instant();
                match drag.phase {
                    Phase::Down => drag.data = s.query_editor_height,
                    Phase::Move => {
                        s.query_editor_height = (drag.data + drag.dy)
                            .clamp(theme::size::query_editor_min, theme::size::query_editor_max)
                            .min(editor_ceiling)
                    }
                    _ => {}
                }
            });
        let query_find_input = TextInput::new(&s.query_find_text)
            .placeholder("Find in results")
            .label("Find in results")
            .width(Some(160.0))
            .on_edit(|s: &mut State| {
                let query = s.query_find_text.text.clone();
                apply_query_find(s, query);
                &mut s.query_find_text
            })
            .on_key(escape_text_input)
            .build(&k)
            .focus_return("query-grid")
            .key("query-grid-find");
        let query_find_previous = Button::new("Previous match")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("‹ Prev").font(font).color(ink))
            .help("Previous match")
            .disabled(s.query_grid.find_count() == 0)
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                s.query_grid.find_previous();
                s.query_grid.reveal_current_find(tx);
            })
            .build(&k)
            .key("query-find-previous");
        let query_find_next = Button::new("Next match")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("Next ›").font(font).color(ink))
            .help("Next match")
            .disabled(s.query_grid.find_count() == 0)
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                s.query_grid.find_next();
                s.query_grid.reveal_current_find(tx);
            })
            .build(&k)
            .key("query-find-next");
        let query_find_clear = Button::new("Clear find")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("× Clear").font(font).color(ink))
            .help("Clear find")
            .disabled(s.query_find_text.text.is_empty())
            .on_press(|s: &mut State| {
                s.query_find_text.text.clear();
                s.query_grid.set_find_query(String::new());
            })
            .build(&k)
            .key("query-find-clear");
        let query_find_toggle = IconButton::new(&rune_theme_opencode::icons::MAGNIFYING_GLASS)
            .variant(IconButtonVariant::Ghost)
            .expanded(s.query_find_visible)
            .label("Find in results")
            .help("Find in results")
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                if state.query_find_visible {
                    close_query_find(state, Some(tx));
                } else {
                    open_query_find(state);
                }
            })
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd("f").keycaps())
            .key("query-find-toggle");
        let find_status = if s.query_grid.find_count() == 0 {
            s.query_grid.find_count_text()
        } else {
            format!("{} matches", s.query_grid.find_count_text())
        };
        let query_find_controls = row()
            .gap(6.0)
            .center_y()
            .child(query_find_input)
            .child(
                text(find_status)
                    .key("query-find-status")
                    .font(k.ty.small)
                    .color(k.c.text_muted),
            )
            .child(query_find_previous)
            .child(query_find_next)
            .child(query_find_clear);
        let query_sort_footer = s.query_local_sort.as_ref().map(|sort| {
            let direction = match sort.direction {
                my_dbms_ffi::TableSortDirection::Ascending => "ascending",
                my_dbms_ffi::TableSortDirection::Descending => "descending",
            };
            format!("Sorted by {} ({})", sort.column, direction)
        });
        // One phase-aware status row owns the whole empty state. It sits in
        // the results pane, never against the splitter, and Running/Error can
        // no longer be labelled "No result columns".
        let status_view = query::query_view::status_view(s, cx, &k);
        let results = if s.query_grid.column_count() == 0 {
            col()
                .key("sql-results")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .gap(10.0)
                .padding(16.0)
                .child(status_view)
        } else {
            let selected_count = s.query_grid.selected_row_indices().len();
            let mut results = col()
                .key("sql-results")
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .gap(6.0)
                .px(8.0)
                .pb(6.0)
                .child(status_view)
                .child(query::query_view::result_sql_view(s, &k).mb(2.0))
                .child(
                    grid::horizontal_scroll(
                        "query-grid",
                        s,
                        grid::build_with_header_menu_layer(
                            s,
                            &k,
                            query_grid_sort,
                            None,
                            Some(query::query_view::inspect_query_row::<State>),
                            None,
                            Some(cell_menu_host::dispatch),
                            Some(query_header_menu_sort),
                            Some(query_header_timestamp_options),
                            Some(query_header_timestamp_action),
                            Some(overlays),
                        ),
                        true,
                        &k,
                    )
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0),
                );
            let mut footer = row()
                .key("query-results-footer")
                .w_full()
                .gap(10.0)
                .center_y()
                .px(8.0)
                .py(3.0)
                .child(
                    text(match s.query_grid.row_count() {
                        0 => "No matching rows".to_owned(),
                        1 => "1 row".to_owned(),
                        rows => format!("Rows 1–{rows}"),
                    })
                    .key("query-results-count")
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .min_w(0.0)
                    .truncate(),
                );
            if selected_count > 1 {
                footer = footer.child(
                    text(format!("{selected_count} selected"))
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .min_w(0.0)
                        .truncate(),
                );
            }
            if let Some(sort) = query_sort_footer {
                footer = footer.child(
                    text(sort)
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .min_w(0.0)
                        .truncate(),
                );
            }
            results = results.child(
                footer.child(el().grow(1.0)).child(
                    text("Query results are read-only")
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .min_w(0.0)
                        .truncate(),
                ),
            );
            if s.query_find_visible {
                results = results.child(query_find_controls);
            }
            results = results.child(
                row()
                    .key("query-results-actions")
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .px(8.0)
                    .py(4.0)
                    .radius(8.0)
                    .fill(k.c.layer_01)
                    .child(footer_action(
                        Button::new("Copy rows")
                            .variant(ButtonVariant::Neutral)
                            .disabled(selected_count == 0)
                            .on_press_tx(copy_grid_selection)
                            .build(&k)
                            .key("query-copy-selected"),
                        selected_count == 0,
                    ))
                    .child(footer_action(
                        Button::new("Export selected…")
                            .variant(ButtonVariant::Neutral)
                            .disabled(selected_count == 0)
                            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                                popup_guard::opened(tx);
                                state.export_open = true;
                                state.export_all_rows = false;
                                state.export_include_headers = true;
                                state.selected_export_error = None;
                            })
                            .build(&k)
                            .key("query-export-open"),
                        selected_count == 0,
                    ))
                    .child(footer_action(
                        Button::new("Export results…")
                            .variant(ButtonVariant::Neutral)
                            .disabled(s.query_grid.row_count() == 0)
                            .help("Export every row in the current query result")
                            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                                popup_guard::opened(tx);
                                state.export_open = true;
                                state.export_all_rows = true;
                                state.export_include_headers = true;
                                state.selected_export_error = None;
                            })
                            .build(&k)
                            .key("query-export-results-open"),
                        s.query_grid.row_count() == 0,
                    ))
                    .child(
                        Button::new("Scratchpad")
                            .variant(ButtonVariant::Neutral)
                            .help("Toggle investigation scratchpad")
                            .on_press(|state: &mut State| {
                                state.scratchpad_open = !state.scratchpad_open
                            })
                            .build(&k)
                            .help_keys(keybind_catalog::Chord::cmd_shift("y").keycaps())
                            .key("query-toggle-scratchpad"),
                    )
                    .child(query_find_toggle),
            );
            results
        };
        let results = if s.query_inspector.is_some() {
            row()
                .key("sql-grid-inspector")
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .gap(8.0)
                .px(8.0)
                .child(results.shrink())
                .child(query::query_view::query_inspector_view(s, &k).shrink())
        } else {
            results
        };
        // The plan is a bounded sibling of the results, never a child of the
        // editor column: an overflowing plan must not paint over the grid.
        let plan_copy = Button::new("Copy prompt for AI")
            .variant(ButtonVariant::Neutral)
            .control_size(rune_kit::ControlSize::Small)
            .help("Copy the redacted SQL and parsed plan evidence for review")
            .on_press_tx(copy_query_plan_prompt)
            .build(&k)
            .key("query-plan-copy-prompt");
        let plan_present = s.query_model.controller.explain_error().is_some()
            || (s.query_model.controller.explain_plan().is_some()
                && s.query_model.controller.explain_visible());
        let results = if plan_present {
            // State::default() (the test and capture fixture) leaves the height
            // unset at 0; treat that as the product default rather than the
            // smallest allowed pane.
            let plan_height = if s.query_plan_height > 0.0 {
                s.query_plan_height
            } else {
                theme::size::query_plan_default
            }
            .clamp(theme::size::query_plan_min, theme::size::query_plan_max);
            let plan_splitter = rune::row()
                .key("query-plan-splitter")
                .h(theme::size::splitter)
                .w_full()
                .center()
                .cursor(Cursor::ResizeRow)
                .fill(k.c.layer_01)
                .help("Drag to resize the Explain plan")
                .child(rune::el().w(36.0).h(3.0).radius(2.0).fill(k.c.border_muted))
                .on_drag(|s: &mut State, drag: &mut Drag, tx: &mut Tx| {
                    tx.instant();
                    match drag.phase {
                        // The pane renders at the product default when no height
                        // was stored yet, so the drag must start from what the
                        // user sees, not from 0.
                        Phase::Down => {
                            drag.data = if s.query_plan_height > 0.0 {
                                s.query_plan_height
                            } else {
                                theme::size::query_plan_default
                            }
                        }
                        Phase::Move => {
                            s.query_plan_height = (drag.data - drag.dy)
                                .clamp(theme::size::query_plan_min, theme::size::query_plan_max)
                        }
                        _ => {}
                    }
                });
            col()
                .key("sql-results-with-plan")
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .gap(6.0)
                .child(results)
                .child(plan_splitter)
                .child(
                    col()
                        .key("query-plan-pane")
                        .w_full()
                        .h(plan_height)
                        .max_h(theme::size::query_plan_max)
                        .min_h(theme::size::query_plan_min)
                        .child(query::explain_view::plan_view::<State>(s, &k))
                        .child(
                            row()
                                .key("query-plan-actions")
                                .absolute(0.0, 0.0)
                                .w_full()
                                .h(28.0)
                                .center_y()
                                .px(10.0)
                                .justify_end()
                                .child(plan_copy),
                        ),
                )
        } else {
            // Keep the plan's empty sentinel mounted so callers/tests can still
            // observe "no plan" without it occupying any layout space.
            results.child(query::explain_view::plan_view::<State>(s, &k))
        };
        content = col()
            .key("sql-workspace")
            .w_full()
            .h_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .gap(0.0)
            .child(query_editor)
            .child(split_handle)
            .child(results);
    } else if s.has_page {
        // The browse column owns the heading, filters, and grid, while
        // the status footer stays full-width below it. Both wrappers stay
        // mounted whether or not the inspector is open so the grid's element
        // path never changes; Rune uses that path to pair the two presses of a
        // double-click.
        let mut browse = col()
            .key("browse-main-column")
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .gap(0.0);
        let refresh_table = s.table.clone();
        let page_refresh = IconButton::new(&rune_theme_opencode::icons::REFRESH)
            .variant(IconButtonVariant::Ghost)
            .label("Refresh page")
            .help("Explicitly reload the current page without changing filters")
            .disabled(s.loading)
            .on_press(move |s: &mut State| {
                if let Some(table) = refresh_table.clone() {
                    choose_table(s, table, true);
                }
            })
            .build(&k)
            .key("browse-page-refresh");
        let page_stop = IconButton::new(&rune_theme_opencode::icons::STOP)
            .variant(IconButtonVariant::Ghost)
            .label("Stop loading")
            .help("Stop loading this page")
            .disabled(!s.loading)
            .on_press(stop_page_load)
            .build(&k)
            .key("browse-stop-loading");
        let page_sizes = ["25", "50", "100", "200"];
        let current_size = s.browse.page_size_value().to_string();
        let size_select = Select::new("page-size", &page_sizes)
            .label("Rows")
            .appearance(SelectAppearance::Field)
            .width(100.0)
            .current(Some(current_size.as_str()))
            .open(s.page_size_select_open)
            .on_toggle(|s: &mut State| s.page_size_select_open = !s.page_size_select_open)
            .on_close(|s: &mut State| s.page_size_select_open = false)
            .on_choose(select_page_size)
            .build(&k, overlays);
        let first_page_button = Button::new("First page")
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label_with(|font, ink| text("«").font(font).color(ink))
            .help("First page")
            .disabled(s.browse.offset == 0 || s.loading)
            .on_press(first_page)
            .build(&k)
            .key("browse-page-first");
        let previous = Button::new("Previous page")
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label_with(|font, ink| text("‹").font(font).color(ink))
            .help("Previous page")
            .disabled(s.browse.offset == 0 || s.loading)
            .on_press(previous_page)
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd("left").keycaps())
            .key("browse-page-previous");
        let next = Button::new("Next page")
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label_with(|font, ink| text("›").font(font).color(ink))
            .help("Next page")
            .disabled(!s.has_page || s.loading || !s.grid_has_more)
            .on_press(next_page)
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd("right").keycaps())
            .key("browse-page-next");
        let bar_total = match row_count_host::Host::row_count_host(s).state() {
            row_count_host::RowCountState::Available(count) => Some(count),
            _ => None,
        };
        let last = Button::new("Last page")
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label_with(|font, ink| text("⇥").font(font).color(ink))
            .help("Last page")
            .disabled(s.loading || bar_total.is_none())
            .on_press(last_page)
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd_shift("right").keycaps())
            .key("browse-page-last");
        let paging_cluster = row()
            .key("browse-page-cluster")
            .gap(2.0)
            .center_y()
            .child(first_page_button)
            .child(previous)
            .child(next)
            .child(last);
        let filter_height = if s.filter_editor_expanded {
            (56.0 + s.filter_editor.rows.len().min(3) as f32 * 34.0).clamp(90.0, 192.0)
        } else {
            theme::size::filter_bar
        };
        let filter_editor = filter_editor_view::view(s, cx, &k, overlays)
            .key("browse-filter-editor")
            .role("search")
            .w_full()
            .h(filter_height);
        let filter_editor = if s.filter_editor_expanded {
            filter_editor.min_h(90.0)
        } else {
            filter_editor
        };
        let find_input = TextInput::new(&s.grid_find_text)
            .placeholder("Find on page")
            .label("Find on page")
            .width(Some(160.0))
            .on_edit(|s: &mut State| {
                let query = s.grid_find_text.text.clone();
                s.grid.set_find_query(query);
                &mut s.grid_find_text
            })
            .on_key(escape_text_input)
            .build(&k)
            .key("browse-grid-find");
        let find_previous = Button::new("Previous match")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("‹").font(font).color(ink))
            .help("Previous match")
            .disabled(s.grid.find_count() == 0)
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                s.grid.find_previous();
                s.grid.reveal_current_find(tx);
            })
            .build(&k)
            .key("browse-find-previous");
        let find_next = Button::new("Next match")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("›").font(font).color(ink))
            .help("Next match")
            .disabled(s.grid.find_count() == 0)
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                s.grid.find_next();
                s.grid.reveal_current_find(tx);
            })
            .build(&k)
            .key("browse-find-next");
        let clear_find = Button::new("Clear find")
            .variant(ButtonVariant::Neutral)
            .label_with(|font, ink| text("×").font(font).color(ink))
            .help("Clear find")
            .disabled(s.grid_find_text.text.is_empty())
            .on_press(|s: &mut State| {
                s.grid_find_text.text.clear();
                s.grid.set_find_query(String::new());
            })
            .build(&k)
            .key("browse-find-clear");
        let find_toggle = IconButton::new(&rune_theme_opencode::icons::MAGNIFYING_GLASS)
            .variant(IconButtonVariant::Ghost)
            .expanded(s.grid_find_visible)
            .label("Find in page")
            .help("Find in page")
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                if state.grid_find_visible {
                    state.grid_find_visible = false;
                    state.grid_find_text.replace_text(String::new());
                    state.grid_find_text.focused = false;
                    state.grid.set_find_query(String::new());
                    tx.focus("browse-grid", false);
                } else {
                    state.grid_find_visible = true;
                    state.grid_find_text.focused = true;
                }
            })
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd("f").keycaps())
            .key("browse-find-toggle");
        let find_controls = if s.grid_find_visible {
            row()
                .gap(6.0)
                .center_y()
                .child(find_input.focus_return("browse-grid"))
                .child(
                    text(s.grid.find_count_text())
                        .font(k.ty.small)
                        .color(k.c.text_muted),
                )
                .child(find_previous)
                .child(find_next)
                .child(clear_find)
                .child({
                    let matches = s.grid.find_count();
                    if s.grid_find_text.text.trim().is_empty() {
                        rune::el()
                    } else {
                        text(format!(
                            "{matches} match{} on this page",
                            if matches == 1 { "" } else { "es" }
                        ))
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .key("browse-find-match-summary")
                    }
                })
        } else {
            rune::el()
        };
        browse = browse.child(filter_editor);
        if s.browse.filter_loading {
            // Filter-driven reloads keep the grid mounted: only this thin strip
            // and its Cancel action appear directly below the filter rows.
            browse = browse.child(
                row()
                    .key("filter-loading-row")
                    .w_full()
                    .h(24.0)
                    .center_y()
                    .gap(8.0)
                    .child(
                        filter_editor_view::filter_loading_bar(&k, cx.is_reduced_motion())
                            .grow(1.0),
                    )
                    .child(
                        Button::new("Cancel")
                            .variant(ButtonVariant::Ghost)
                            .control_size(rune_kit::ControlSize::Small)
                            .help("Stop loading this page")
                            .on_press(stop_page_load)
                            .build(&k)
                            .key("filter-loading-cancel"),
                    ),
            );
        }
        let scratchpad_toggle = IconButton::new(&rune_theme_opencode::icons::FILE_DOCUMENT)
            .variant(IconButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .expanded(s.scratchpad_open)
            .label("Scratchpad")
            .help("Toggle investigation scratchpad")
            .on_press(|state: &mut State| state.scratchpad_open = !state.scratchpad_open)
            .build(&k)
            .help_keys(keybind_catalog::Chord::cmd_shift("y").keycaps())
            .key("toggle-scratchpad");
        let show_empty_state = s.grid.row_count() == 0 && !s.loading && s.error.is_none();
        let browse_grid = grid::horizontal_scroll(
            "browse-grid",
            s,
            grid::build_with_header_menu_layer(
                s,
                &k,
                request_table_sort,
                Some(select_grid_row),
                Some(inspect_grid_row),
                Some(open_grid_cell),
                Some(cell_menu_host::dispatch),
                Some(header_menu_sort),
                Some(header_timestamp_options),
                Some(header_timestamp_action),
                Some(overlays),
            ),
            true,
            &k,
        )
        .min_w(0.0)
        .min_h(0.0);
        if let Some(error) = s.retained_data_error.as_deref() {
            let banner_message = error.to_owned();
            browse = browse.child(
                row()
                    .key("retained-data-error-banner")
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .padding(6.0)
                    .radius(6.0)
                    .fill(k.c.warning.bg)
                    .border(1.0, k.c.warning.border)
                    .child(text("⚠").font(k.ty.ui_medium).color(k.c.warning.fg))
                    .child(
                        text(banner_message)
                            .font(k.ty.small)
                            .color(k.c.text_base)
                            .wrap_anywhere()
                            .grow(1.0),
                    )
                    .child(
                        Button::new("Retry")
                            .variant(ButtonVariant::Neutral)
                            .control_size(rune_kit::ControlSize::Small)
                            .on_press(|state: &mut State| {
                                clear_retained_browse_error(state);
                                request_table_page(state, false, state.browse.sort.clone());
                            })
                            .build(&k)
                            .key("retained-error-retry"),
                    )
                    .child(
                        IconButton::new(&rune_theme_opencode::icons::CLOSE)
                            .variant(IconButtonVariant::Ghost)
                            .label("Dismiss error")
                            .help("Dismiss this error; the displayed page is kept.")
                            .on_press(clear_retained_browse_error)
                            .build(&k)
                            .key("retained-error-dismiss"),
                    ),
            );
        }
        browse = browse.child(if show_empty_state {
            browse_grid
        } else {
            browse_grid.grow(1.0)
        });
        if show_empty_state {
            let filter_count = s.browse.filters.len();
            let (title, detail) = empty_browse_copy(filter_count, s.browse.offset);
            let mut actions = row().gap(8.0);
            if filter_count > 0 {
                actions = actions.child(
                    Button::new("Clear filters")
                        .variant(ButtonVariant::Neutral)
                        .on_press(|state: &mut State| {
                            filter_editor_view::clear_applied_filters(state)
                        })
                        .build(&k)
                        .key("browse-empty-state-clear-filters"),
                );
            }
            if s.browse.offset > 0 {
                actions = actions.child(
                    Button::new("First page")
                        .variant(ButtonVariant::Neutral)
                        .on_press(first_page)
                        .build(&k)
                        .key("browse-empty-state-first-page"),
                );
            }
            browse = browse.child(
                col()
                    .key("browse-empty-state")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .center()
                    .gap(8.0)
                    .child(
                        text(title)
                            .key("browse-empty-state-title")
                            .font(theme::text::heading())
                            .color(k.c.text_base),
                    )
                    .child(
                        text(detail)
                            .key("browse-empty-state-detail")
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                    )
                    .child(actions),
            );
        }
        let mut workspace = row()
            .key("browse-grid-inspector")
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .gap(0.0)
            .child(browse);
        if let Some(inspector) = &s.inspector {
            workspace = workspace
                .child(inspector_divider(s.inspector_width, &k))
                .child(tabs_view::with_panel_motion(
                    grid::inspector::with_row_inspector_morph(
                        row_inspector(s, inspector, &k),
                        s.inspector.as_ref().map(|row| row.row_identity.as_str()),
                        cx.is_reduced_motion(),
                    ),
                    cx.is_reduced_motion(),
                ));
        }
        content = content.child(workspace);
        let auto_paused = s.browse_refresh.pause_help();
        let auto_trigger = Button::new(s.browse_refresh.label())
            .variant(ButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .help(auto_paused.clone().unwrap_or_else(|| {
                "Refresh this table automatically every 5, 10, or 30 seconds".into()
            }))
            .on_press(|state: &mut State| {
                state.auto_refresh_menu_open = !state.auto_refresh_menu_open
            })
            .build(&k)
            .key("browse-auto-refresh");
        let mut auto_menu = Menu::new("browse-auto-refresh-menu")
            .trigger(auto_trigger)
            .open(s.auto_refresh_menu_open)
            .min_width(160.0)
            .placement(Placement::TopStart);
        for (interval, label) in [
            (None, "Off"),
            (
                Some(auto_refresh::AutoRefreshInterval::FiveSeconds),
                "5 seconds",
            ),
            (
                Some(auto_refresh::AutoRefreshInterval::TenSeconds),
                "10 seconds",
            ),
            (
                Some(auto_refresh::AutoRefreshInterval::ThirtySeconds),
                "30 seconds",
            ),
        ] {
            auto_menu = auto_menu.item(
                MenuItem::new(label)
                    .checked(s.browse_refresh.interval() == interval)
                    .on_select(move |state: &mut State| {
                        state.auto_refresh_menu_open = false;
                        state.browse_refresh.set_interval(interval);
                    }),
            );
        }
        let auto_menu = auto_menu
            .on_close(|state: &mut State| state.auto_refresh_menu_open = false)
            .build(&k, overlays);
        let mut auto_controls = row().gap(4.0).center_y().child(auto_menu);
        if s.browse_refresh.is_on() {
            auto_controls = auto_controls.child(
                el().key("browse-auto-refresh-live")
                    .w(theme::size::dot)
                    .h(theme::size::dot)
                    .radius(theme::size::dot / 2.0)
                    .fill(k.c.success.fg),
            );
        }
        if let Some(reason) = auto_paused {
            auto_controls = auto_controls.child(
                text(reason)
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .key("browse-auto-refresh-reason"),
            );
        }
        if s.browse_refresh.is_on() {
            auto_controls = auto_controls.child(
                IconButton::new(&rune_theme_opencode::icons::CLOSE)
                    .variant(IconButtonVariant::Ghost)
                    .label("Stop auto-refresh")
                    .help("Stop auto-refresh")
                    .on_press(|state: &mut State| state.browse_refresh.set_interval_off())
                    .build(&k)
                    .key("browse-auto-refresh-stop"),
            );
        }
        let selected_count = s.grid.selected_row_indices().len();
        let selection_segment = if selected_count > 1 {
            text(format!("{selected_count} selected"))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .key("browse-selection-count")
        } else {
            el()
        };
        let enabled_filters = s
            .filter_editor
            .rows
            .iter()
            .filter(|row| row.enabled)
            .count();
        let active_sort = if s.grid.local_sort_enabled() {
            s.browse.local_sort.as_ref()
        } else {
            s.browse.sort.as_ref()
        };
        let bar_sort = active_sort.map(|sort| status_bar::SortSummary {
            column: sort.column.clone(),
            direction: sort.direction,
            scope: if s.grid.local_sort_enabled() {
                status_bar::SortScope::Page
            } else {
                status_bar::SortScope::Database
            },
        });
        let bar_state = if s.loading {
            status_bar::BarState::Loading
        } else if let Some(error) = s.grid.local_sort_error().or(s.error.as_deref()) {
            status_bar::BarState::Error(error.to_owned())
        } else if s.status.contains("Stopped") || s.status.contains("Cancelled") {
            status_bar::BarState::Cancelled
        } else {
            status_bar::BarState::Ready
        };
        let bar = status_bar::StatusBarSnapshot {
            first_row: (s.grid.row_count() > 0).then_some(s.browse.offset + 1),
            rows_on_page: s.grid.row_count(),
            total: bar_total,
            count_help: row_count_host::Host::row_count_host(s).state().help_text(),
            enabled_filters,
            sort: bar_sort,
            freshness: s
                .page_loaded_at
                .is_some()
                .then(|| s.page_freshness_label.clone()),
            exact_count_loading: row_count_host::Host::row_count_host(s).is_resolving_exact_count(),
            state: bar_state,
            notice: if s.status == CURRENT_VIEW_SQL_COPY_TITLE {
                s.status_detail.clone()
            } else {
                None
            },
            hide_diagnostics: compact_footer,
        };
        let status_bar_view = status_bar::view(&bar, s, &k);
        let background_export_indicator = if s.complete_table_export_ui.background {
            s.complete_table_export.running_progress().map(|progress| {
                let ui = &s.complete_table_export_ui;
                let table = ui
                    .table
                    .as_deref()
                    .or(ui.owner_table.as_deref())
                    .unwrap_or("table");
                let elapsed = ui
                    .started_at
                    .map(|started| started.elapsed())
                    .unwrap_or_default();
                row()
                    .key("complete-export-background-indicator")
                    .gap(6.0)
                    .center_y()
                    .child(
                        text(format!(
                            "Exporting {table} · {} rows · {}",
                            progress.rows,
                            complete_table_export_dispatch::format_export_elapsed(elapsed)
                        ))
                        .font(k.ty.small)
                        .color(k.c.text_muted),
                    )
                    .child(
                        Button::new("Show progress")
                            .variant(ButtonVariant::Neutral)
                            .control_size(rune_kit::ControlSize::Small)
                            .on_press(complete_table_export_dispatch::show_progress)
                            .build(&k)
                            .key("complete-export-show-progress"),
                    )
                    .child(
                        Button::new("Cancel")
                            .variant(ButtonVariant::Ghost)
                            .control_size(rune_kit::ControlSize::Small)
                            .on_press(complete_table_export_dispatch::cancel)
                            .build(&k)
                            .key("complete-export-background-cancel"),
                    )
            })
        } else {
            None
        };
        let rule = || el().w(1.0).h(16.0).fill(k.c.border_muted);
        let no_selection = selected_count == 0;
        let copy_label = if selected_count > 1 {
            format!("Copy {selected_count} rows")
        } else {
            "Copy rows".to_owned()
        };
        let export_selected_label = if selected_count > 1 {
            format!("Export {selected_count} rows…")
        } else {
            "Export selected…".to_owned()
        };
        // One labeled menu instead of four indistinguishable icon buttons.
        let row_copy_items = [
            (grid::TypedExportFormat::Json, "Copy row as JSON"),
            (grid::TypedExportFormat::Markdown, "Copy row as Markdown"),
            (grid::TypedExportFormat::Csv, "Copy row as CSV"),
            (grid::TypedExportFormat::JsonLines, "Copy row as JSON Lines"),
            (grid::TypedExportFormat::InsertSql, "Copy row as SQL INSERT"),
        ]
        .into_iter()
        .map(|(format, label)| {
            MenuItem::new(label).disabled(no_selection).on_select_tx(
                move |state: &mut State, tx: &mut Tx| {
                    state.browse_actions_menu = false;
                    copy_selection_as(state, format, tx);
                },
            )
        })
        .collect::<Vec<_>>();
        let export_trigger = Button::new("Copy / export")
            .variant(ButtonVariant::Neutral)
            .control_size(rune_kit::ControlSize::Small)
            .help("Copy or export the selected rows")
            .on_press(|state: &mut State| {
                state.browse_actions_menu = !state.browse_actions_menu;
            })
            .build(&k)
            .key("browse-actions-trigger");
        let mut copy_item = MenuItem::new(copy_label)
            .shortcut("⌘C")
            .disabled(no_selection)
            .on_select_tx(|state: &mut State, tx: &mut Tx| {
                state.browse_actions_menu = false;
                copy_grid_selection(state, tx);
            });
        if no_selection {
            copy_item = copy_item.description("Select rows in the grid first");
        }
        let mut export_menu = Menu::new("browse-actions-menu")
            .trigger(export_trigger)
            .open(s.browse_actions_menu)
            .min_width(240.0)
            .placement(Placement::TopStart)
            .item(copy_item)
            .separator();
        for item in row_copy_items {
            export_menu = export_menu.item(item);
        }
        let export_menu = export_menu
            .separator()
            .item(
                MenuItem::new("Copy query")
                    .shortcut("⇧⌘C")
                    .disabled(s.displayed_browse_request.is_none())
                    .on_select_tx(|state: &mut State, tx: &mut Tx| {
                        state.browse_actions_menu = false;
                        copy_current_view_sql(state, tx);
                    }),
            )
            .separator()
            .item(
                MenuItem::new(export_selected_label)
                    .disabled(no_selection)
                    .on_select(|state: &mut State| {
                        state.browse_actions_menu = false;
                        state.export_open = true;
                        state.export_all_rows = false;
                        state.export_include_headers = true;
                        state.selected_export_error = None;
                    }),
            )
            .item(
                MenuItem::new("Export full table…").on_select(|state: &mut State| {
                    state.browse_actions_menu = false;
                    complete_table_export_dispatch::open(state);
                }),
            )
            .on_close(|state: &mut State| state.browse_actions_menu = false)
            .build(&k, overlays);
        let refresh_or_stop = if s.loading { page_stop } else { page_refresh };
        let overflow_menu = if compact_footer {
            let diagnostics_label = status_bar::Host::diagnostics_label(s).unwrap_or("Diagnostics");
            let trigger = IconButton::new(&rune_theme_opencode::icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Small)
                .expanded(s.browse_footer_overflow_open)
                .label("More footer actions")
                .help("Page size, auto-refresh, refresh, and diagnostics")
                .on_press(|state: &mut State| {
                    state.browse_footer_overflow_open = !state.browse_footer_overflow_open
                })
                .build(&k)
                .key("browse-footer-overflow");
            let mut menu = Menu::new("browse-footer-overflow-menu")
                .trigger(trigger)
                .open(s.browse_footer_overflow_open)
                .min_width(240.0)
                .placement(Placement::TopStart);
            for size in page_sizes {
                menu = menu.item(
                    MenuItem::new(format!("Rows per page: {size}"))
                        .checked(s.browse.page_size_value().to_string() == size)
                        .on_select_tx(move |state: &mut State, tx: &mut Tx| {
                            state.browse_footer_overflow_open = false;
                            select_page_size(state, size, tx);
                        }),
                );
            }
            menu = menu.separator();
            for (interval, label) in [
                (None, "Auto-refresh off"),
                (
                    Some(auto_refresh::AutoRefreshInterval::FiveSeconds),
                    "Auto-refresh: 5 seconds",
                ),
                (
                    Some(auto_refresh::AutoRefreshInterval::TenSeconds),
                    "Auto-refresh: 10 seconds",
                ),
                (
                    Some(auto_refresh::AutoRefreshInterval::ThirtySeconds),
                    "Auto-refresh: 30 seconds",
                ),
            ] {
                menu = menu.item(
                    MenuItem::new(label)
                        .checked(s.browse_refresh.interval() == interval)
                        .on_select(move |state: &mut State| {
                            state.browse_footer_overflow_open = false;
                            state.browse_refresh.set_interval(interval);
                        }),
                );
            }
            if s.browse_refresh.is_on() {
                menu = menu.item(MenuItem::new("Stop auto-refresh").on_select(
                    |state: &mut State| {
                        state.browse_footer_overflow_open = false;
                        state.browse_refresh.set_interval_off();
                    },
                ));
            }
            let overflow = menu
                .separator()
                .item(
                    MenuItem::new(if s.loading {
                        "Stop loading"
                    } else {
                        "Refresh page"
                    })
                    .on_select(|state: &mut State| {
                        state.browse_footer_overflow_open = false;
                        if state.loading {
                            stop_page_load(state);
                        } else if let Some(table) = state.table.clone() {
                            choose_table(state, table, true);
                        }
                    }),
                )
                .item(
                    MenuItem::new(diagnostics_label).on_select_tx(|state: &mut State, tx| {
                        state.browse_footer_overflow_open = false;
                        open_diagnostics(state, tx);
                    }),
                )
                .on_close(|state: &mut State| state.browse_footer_overflow_open = false)
                .build(&k, overlays);
            Some(overflow)
        } else {
            None
        };
        // Status is pinned on the left so it is never squeezed; the action
        // cluster follows and the row scrolls horizontally when it overflows.
        // The background-export indicator joins the same row right after the
        // status so its Show progress / Cancel actions stay in reach.
        let mut footer = row()
            .key("browse-status-footer")
            .w_full()
            .min_h(28.0)
            .scroll_x()
            .scroll_edge_fade(12.0)
            .center_y()
            .gap(6.0)
            .child(status_bar_view)
            .child(rule());
        if let Some(indicator) = background_export_indicator {
            footer = footer.child(indicator).child(rule());
        }
        footer = footer
            .child(find_toggle)
            .child(find_controls)
            .child(rule())
            .child(export_menu)
            .child(rule())
            // The pager and scratchpad are the controls a user reaches for most
            // often, so they come before the low-frequency controls and stay
            // inside the viewport at the minimum size.
            .child(paging_cluster)
            .child(scratchpad_toggle);
        if compact_footer {
            if let Some(menu) = overflow_menu {
                footer = footer.child(menu);
            }
        } else {
            footer = footer
                .child(size_select)
                .child(refresh_or_stop)
                .child(auto_controls);
        }
        footer = footer.child(rule()).child(selection_segment);
        content = content.child(footer);
    } else if s.table.is_some() {
        content = content.child(browse_state_view::view(s, &k));
    } else {
        content = content.child(if s.loading {
            text("Loading tables…")
                .font(k.ty.body)
                .color(k.c.text_muted)
        } else {
            browse_state_view::no_table_selected(s, &k)
        });
    }
    if s.cell_editor.is_some() {
        let (editor_width, editor_height) =
            cell_editor_size(s.cell_editor_width, s.cell_editor_height);
        let editor = cell_editor_view::view(s, cx, &k)
            .key("cell-editor-modal-content")
            .label("Cell details")
            .w(editor_width)
            .h(editor_height)
            .max_w(860.0)
            .max_h(580.0)
            .radius(12.0)
            .border(1.0, k.c.border_muted)
            .fill(k.c.layer_01)
            .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
            .border_gradient(
                1.0,
                theme::color(theme::PAPER).alpha(0.22),
                k.c.border_muted,
            )
            .child(cell_editor_resize_handle(editor_width, editor_height))
            .transition(Transition::scale(0.97).combined(Transition::opacity()))
            .focus_return(if s.route == Route::Sql {
                "query-grid"
            } else {
                "browse-grid"
            })
            .modal(true, dismiss_cell_editor_modal);
        overlays.push(
            rune::el()
                .key("cell-editor-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(theme::scrim(k.dark))
                .a11y_hidden(),
        );
        overlays.push(
            rune::el()
                .key("cell-editor-modal-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(20.0)
                .center()
                .child(editor),
        );
    }
    if s.row_delete_confirmation.is_some() {
        let sheet = row_delete_host::view(s, &k)
            .key("row-delete-modal-content")
            .label("Delete row")
            .w(520.0)
            .max_w(560.0)
            .radius(12.0)
            .border(1.0, k.c.border_muted)
            .fill(k.c.layer_01)
            .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
            .transition(Transition::scale(0.97).combined(Transition::opacity()))
            .focus_return(if s.route == Route::Sql {
                "query-grid"
            } else {
                "browse-grid"
            })
            .modal(true, dismiss_row_delete_modal);
        overlays.push(
            rune::el()
                .key("row-delete-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(theme::scrim(k.dark))
                .a11y_hidden(),
        );
        overlays.push(
            rune::el()
                .key("row-delete-modal-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(20.0)
                .center()
                .child(sheet),
        );
    }
    if s.pending_tab_close.is_some() {
        let sheet = tabs_host::close_confirmation_view(s, &k)
            .key("tab-close-modal-content")
            .w(440.0)
            .max_w(500.0)
            .radius(12.0)
            .border(1.0, k.c.border_muted)
            .fill(k.c.layer_01)
            .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
            .transition(Transition::scale(0.97).combined(Transition::opacity()))
            .focus_return(if s.route == Route::Sql {
                "sql-editor"
            } else {
                "browse-grid"
            })
            .modal(true, tabs_host::cancel_close);
        overlays.push(
            rune::el()
                .key("tab-close-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(theme::scrim(k.dark))
                .a11y_hidden(),
        );
        overlays.push(
            rune::el()
                .key("tab-close-modal-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(20.0)
                .center()
                .child(sheet),
        );
    }
    if s.export_open {
        let rows = if s.export_all_rows {
            grid::GridStateAccess::grid_state(s).row_count()
        } else {
            selected_export_count(s)
        };
        let scope = grid::GridStateAccess::grid_state(s).export_column_scope();
        let title = text(export_chooser_title(
            s.export_all_rows,
            rows,
            scope.map(|columns| columns.len()),
        ))
        .font(k.ty.body)
        .color(k.c.text_base)
        .key("export-title");
        let headers = Checkbox::new(s.export_include_headers)
            .label("CSV headers")
            .on_toggle(|state: &mut State| {
                state.export_include_headers = !state.export_include_headers
            })
            .build(&k)
            .key("export-toggle-headers");
        let current_view_sql = (s.route == Route::Browse).then(|| {
            Button::new("Copy SQL for current view")
                .variant(ButtonVariant::Neutral)
                .disabled(!s.has_page || s.displayed_browse_request.is_none())
                .on_press_tx(|state: &mut State, tx: &mut Tx| copy_current_view_sql(state, tx))
                .build(&k)
                .key("export-copy-current-view-sql")
        });
        let csv = Button::new("Copy as CSV")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                copy_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
            })
            .build(&k)
            .key("export-copy-csv");
        let json = Button::new("Copy as JSON")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                copy_selected_export(state, tx, grid::TypedExportFormat::Json, true)
            })
            .build(&k)
            .key("export-copy-json");
        let markdown = Button::new("Copy as Markdown")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                copy_selected_export(state, tx, grid::TypedExportFormat::Markdown, true)
            })
            .build(&k)
            .key("export-copy-markdown");
        let save_csv = Button::new("Export CSV…")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                save_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
            })
            .build(&k)
            .key("export-save-csv");
        let save_json = Button::new("Export JSON…")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                save_selected_export(state, tx, grid::TypedExportFormat::Json, true)
            })
            .build(&k)
            .key("export-save-json");
        let save_markdown = Button::new("Export Markdown…")
            .variant(ButtonVariant::Neutral)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                save_selected_export(state, tx, grid::TypedExportFormat::Markdown, true)
            })
            .build(&k)
            .key("export-save-markdown");
        let sql_supported = s.route == Route::Browse && s.table.is_some();
        let sql = Button::new("Copy as INSERT SQL")
            .variant(ButtonVariant::Neutral)
            .disabled(!sql_supported)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                copy_selected_export(state, tx, grid::TypedExportFormat::InsertSql, true)
            })
            .build(&k)
            .key("export-copy-insert-sql");
        let sql_without_primary_key = Button::new("Copy INSERT SQL (no PK)")
            .variant(ButtonVariant::Neutral)
            .disabled(!sql_supported)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                copy_selected_export(state, tx, grid::TypedExportFormat::InsertSql, false)
            })
            .build(&k)
            .key("export-copy-insert-sql-without-primary-key");
        let save_sql = Button::new("Export INSERT SQL…")
            .variant(ButtonVariant::Neutral)
            .disabled(!sql_supported)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                save_selected_export(state, tx, grid::TypedExportFormat::InsertSql, true)
            })
            .build(&k)
            .key("export-save-insert-sql");
        let save_sql_without_primary_key = Button::new("Export INSERT SQL (no PK)…")
            .variant(ButtonVariant::Neutral)
            .disabled(!sql_supported)
            .on_press_tx(|state: &mut State, tx: &mut Tx| {
                save_selected_export(state, tx, grid::TypedExportFormat::InsertSql, false)
            })
            .build(&k)
            .key("export-save-insert-sql-without-primary-key");
        let close = Button::new("Done")
            .variant(ButtonVariant::Ghost)
            .on_press(|state: &mut State| state.export_open = false)
            .build(&k)
            .key("export-close");
        let copy_grid = export_button_grid(vec![
            Some(csv),
            Some(json),
            Some(markdown),
            current_view_sql,
            Some(sql),
            Some(sql_without_primary_key),
        ]);
        let save_grid = export_button_grid(vec![
            Some(save_csv),
            Some(save_json),
            Some(save_markdown),
            Some(save_sql),
            Some(save_sql_without_primary_key),
        ]);
        overlays.push(
            rune::el()
                .key("export-scrim")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(theme::scrim(k.dark))
                .a11y_hidden(),
        );
        overlays.push(
            rune::el()
                .key("export-panel-layer")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(24.0)
                .center()
                .child(
                    col()
                        .key("export-panel")
                        .label("Export rows")
                        .w(520.0)
                        .gap(10.0)
                        .padding(18.0)
                        .radius(12.0)
                        .border_gradient(
                            1.0,
                            theme::color(theme::PAPER).alpha(0.22),
                            k.c.border_muted,
                        )
                        .fill(k.c.layer_01)
                        .shadow(18.0, 36.0, k.c.scrim.alpha(0.45))
                        .transition(Transition::scale(0.97).combined(Transition::opacity()))
                        .child(title)
                        .child(export_section(
                            "Copy",
                            "export-section-copy",
                            col().gap(8.0).w_full().child(headers).child(copy_grid),
                            &k,
                        ))
                        .child(export_section(
                            "Save to file",
                            "export-section-save",
                            save_grid,
                            &k,
                        ))
                        .child(
                            if sql_supported {
                                text("INSERT targets the current table")
                            } else {
                                text("INSERT unavailable: query results have no source table")
                            }
                            .font(k.ty.small)
                            .color(k.c.text_muted),
                        )
                        .child(
                            text("Full table export")
                                .font(k.ty.small)
                                .color(k.c.text_muted),
                        )
                        .child(
                            Button::new("Export full table…")
                                .variant(ButtonVariant::Neutral)
                                .on_press(|state: &mut State| {
                                    state.export_open = false;
                                    complete_table_export_dispatch::open(state);
                                })
                                .build(&k)
                                .key("export-full-table-open"),
                        )
                        .children(s.selected_export_error.as_ref().map(|error| {
                            text(error)
                                .key("export-panel-error")
                                .role("alert")
                                .font(k.ty.small)
                                .color(k.c.danger.fg)
                                .w_full()
                                .min_w(0.0)
                                .wrap_anywhere()
                        }))
                        .child(close)
                        .focus_return(if s.route == Route::Sql {
                            "query-export-open"
                        } else {
                            "browse-actions-trigger"
                        })
                        .guarded_modal(true, |state: &mut State| state.export_open = false),
                ),
        );
    }
    content
}

fn export_rows_label(state: &State) -> &'static str {
    if state.export_all_rows {
        "all result rows"
    } else {
        "selected rows"
    }
}

/// "Export 1 selected row", "Export 3 selected rows", "Export all 12 rows",
/// with the picked-column scope appended when the grid has one.
fn export_chooser_title(export_all: bool, rows: usize, columns: Option<usize>) -> String {
    let scope = if export_all {
        format!("all {rows}")
    } else {
        format!("{rows} selected")
    };
    let column_suffix = columns.map_or_else(String::new, |columns| {
        format!(
            ", {columns} selected column{}",
            if columns == 1 { "" } else { "s" }
        )
    });
    format!(
        "Export {scope} row{}{column_suffix}",
        if rows == 1 { "" } else { "s" }
    )
}

/// A fixed two-column grid of export buttons. `None` entries are skipped and a
/// lone last button keeps half a row, so every row lines up.
fn export_button_grid(buttons: Vec<Option<El>>) -> El {
    let mut grid = col().gap(8.0).w_full();
    let mut pending: Vec<El> = Vec::new();
    for button in buttons.into_iter().flatten() {
        pending.push(button);
        if pending.len() == 2 {
            grid = grid.child(export_button_row(std::mem::take(&mut pending)));
        }
    }
    if !pending.is_empty() {
        grid = grid.child(export_button_row(pending));
    }
    grid
}

fn export_button_row(buttons: Vec<El>) -> El {
    row().w_full().gap(8.0).equal_columns(2).children(buttons)
}

fn export_section(title: &str, key: &'static str, content: El, k: &Kit) -> El {
    col()
        .gap(6.0)
        .w_full()
        .child(text(title).key(key).font(k.ty.small).color(k.c.text_muted))
        .child(content)
}

fn set_selected_export_error(state: &mut State, message: String) {
    if !state.export_open {
        state.error = Some(match state.error.take() {
            Some(existing) if existing != message => format!("{existing}\n{message}"),
            _ => message.clone(),
        });
    }
    state.selected_export_error = Some(message);
}

fn export_success_status(state: &State, verb: &str) -> String {
    let rows = if state.export_all_rows {
        "All result rows"
    } else {
        "Selected rows"
    };
    format!("{rows} {verb}")
}

fn copy_selected_export(
    state: &mut State,
    tx: &mut Tx,
    format: grid::TypedExportFormat,
    include_primary_key: bool,
) {
    state.selected_export_error = None;
    state.export_generation = state.export_generation.wrapping_add(1);
    let generation = state.export_generation;
    if format == grid::TypedExportFormat::InsertSql && state.route == Route::Sql {
        set_selected_export_error(
            state,
            "INSERT export is unavailable because query results have no source table".into(),
        );
        return;
    }
    let table = state.table.clone().unwrap_or_default();
    let active = if state.route == Route::Sql {
        &state.query_grid
    } else {
        &state.grid
    };
    let snapshot = if state.export_all_rows {
        active.all_rows_export_snapshot(&table)
    } else {
        active.selected_export_snapshot(&table)
    };
    let (page, selected) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            set_selected_export_error(
                state,
                format!("Could not export {}: {error:?}", export_rows_label(state)),
            );
            return;
        }
    };
    let options = grid::ExportOptions {
        include_column_headers: state.export_include_headers,
        include_primary_key,
        column_scope: active.export_column_scope(),
    };
    let route = state.route;
    let context = SelectedExportContext::capture(state);
    let handle = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone()));
    let Some(handle) = handle else {
        match grid::GridState::render_export_snapshot(&page, &selected, format, &options) {
            Ok(content) => {
                tx.copy(content);
                tx.announce("Copied to clipboard.", LiveRegion::Polite);
                state.status = export_success_status(state, "copied");
                state.export_open = false;
            }
            Err(error) => set_selected_export_error(
                state,
                format!("Could not export {}: {error:?}", export_rows_label(state)),
            ),
        }
        return;
    };
    std::thread::spawn(move || {
        let result = grid::GridState::render_export_snapshot(&page, &selected, format, &options);
        handle.update(move |state, tx| {
            if !export_completion_is_current(state, generation, route, &context) {
                return;
            }
            match result {
                Ok(content) => {
                    tx.copy(content);
                    tx.announce("Copied to clipboard.", LiveRegion::Polite);
                    state.status = export_success_status(state, "copied");
                    state.export_open = false;
                }
                Err(error) => set_selected_export_error(
                    state,
                    format!("Could not export {}: {error:?}", export_rows_label(state)),
                ),
            }
        });
    });
}

fn selected_export_count(state: &State) -> usize {
    if state.route == Route::Sql {
        state.query_grid.selected_row_indices().len()
    } else {
        state.grid.selected_row_indices().len()
    }
}

fn export_completion_is_current(
    state: &State,
    generation: u64,
    route: Route,
    context: &SelectedExportContext,
) -> bool {
    state.export_generation == generation
        && state.route == route
        && SelectedExportContext::capture(state) == *context
}

fn copy_current_view_sql(state: &mut State, tx: &mut Tx) {
    let from_export = state.export_open;
    if from_export {
        state.selected_export_error = None;
    }
    if state.route != Route::Browse || !state.has_page {
        return;
    }
    let (Some(database), Some(table), Some(request), Some(engine)) = (
        state.database.clone(),
        state.table.clone(),
        state.displayed_browse_request.clone(),
        state.engine.clone(),
    ) else {
        set_current_view_sql_error(
            state,
            from_export,
            "Current-view SQL is unavailable for this page.".into(),
        );
        return;
    };
    if request.context != SelectedExportContext::capture(state) {
        set_current_view_sql_error(
            state,
            from_export,
            "Current-view SQL is unavailable for this page.".into(),
        );
        return;
    }
    let columns = state.grid.column_metadata();
    if columns.is_empty() {
        set_current_view_sql_error(
            state,
            from_export,
            "Current-view SQL is unavailable for this page.".into(),
        );
        return;
    }

    state.current_view_sql_generation = state.current_view_sql_generation.wrapping_add(1);
    let generation = state.current_view_sql_generation;
    let context = SelectedExportContext::capture(state);
    let displayed_request = request.clone();
    let render = move || {
        engine
            .render_browse_sql(database, table, columns, request.input)
            .map_err(|_| "The SQL for the current view could not be generated.".to_owned())
    };

    if let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) {
        std::thread::spawn(move || {
            let result = render();
            handle.update(move |state, tx| {
                if state.current_view_sql_generation != generation
                    || !state.has_page
                    || SelectedExportContext::capture(state) != context
                    || state.displayed_browse_request.as_ref() != Some(&displayed_request)
                {
                    return;
                }
                finish_current_view_sql_copy(state, tx, result, from_export);
            });
        });
    } else {
        finish_current_view_sql_copy(state, tx, render(), from_export);
    }
}

fn set_current_view_sql_error(state: &mut State, from_export: bool, message: String) {
    if from_export {
        set_selected_export_error(state, message);
    } else {
        state.error = Some(message);
    }
}

fn finish_current_view_sql_copy(
    state: &mut State,
    tx: &mut Tx,
    result: Result<String, String>,
    from_export: bool,
) {
    match result {
        Ok(sql) => {
            tx.copy(sql);
            state.status = CURRENT_VIEW_SQL_COPY_TITLE.into();
            state.status_detail = Some(CURRENT_VIEW_SQL_COPY_DETAIL.into());
            state.export_open = false;
            toast_copy_done(state, "SQL copied");
        }
        Err(message) => set_current_view_sql_error(state, from_export, message),
    }
}

fn partial_export_path(destination: &std::path::Path) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let name = destination
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    destination.with_file_name(format!(
        "{name}.{}.{}.partial",
        std::process::id(),
        sequence
    ))
}

fn write_export_with(
    path: &std::path::Path,
    content: &str,
    writer: impl FnOnce(&std::path::Path, &[u8]) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Write to a sibling partial first so a failed or interrupted write can
    // never truncate the destination (or follow a symlink placed there).
    let partial = partial_export_path(path);
    if let Err(error) = writer(&partial, content.as_bytes()) {
        let _ = std::fs::remove_file(&partial);
        return Err(error);
    }
    match std::fs::rename(&partial, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            Err(error)
        }
    }
}

fn save_selected_export(
    state: &mut State,
    tx: &mut Tx,
    format: grid::TypedExportFormat,
    include_primary_key: bool,
) {
    state.selected_export_error = None;
    state.export_generation = state.export_generation.wrapping_add(1);
    let generation = state.export_generation;
    if format == grid::TypedExportFormat::InsertSql && state.route == Route::Sql {
        set_selected_export_error(
            state,
            "INSERT export is unavailable because query results have no source table".into(),
        );
        return;
    }
    let table = if state.route == Route::Sql {
        "query-results".to_owned()
    } else {
        state
            .table
            .clone()
            .unwrap_or_else(|| "selected-rows".into())
    };
    let active = if state.route == Route::Sql {
        &state.query_grid
    } else {
        &state.grid
    };
    let snapshot = if state.export_all_rows {
        active.all_rows_export_snapshot(&table)
    } else {
        active.selected_export_snapshot(&table)
    };
    let (page, selected) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            set_selected_export_error(
                state,
                format!("Could not export {}: {error:?}", export_rows_label(state)),
            );
            return;
        }
    };
    let options = grid::ExportOptions {
        include_column_headers: state.export_include_headers,
        include_primary_key,
        column_scope: active.export_column_scope(),
    };
    let route = state.route;
    let context = SelectedExportContext::capture(state);
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        let content =
            match grid::GridState::render_export_snapshot(&page, &selected, format, &options) {
                Ok(content) => content,
                Err(error) => {
                    set_selected_export_error(
                        state,
                        format!("Could not export {}: {error:?}", export_rows_label(state)),
                    );
                    return;
                }
            };
        let extension = match format {
            grid::TypedExportFormat::Csv => "csv",
            grid::TypedExportFormat::Json => "json",
            grid::TypedExportFormat::JsonLines => "jsonl",
            grid::TypedExportFormat::InsertSql => "sql",
            grid::TypedExportFormat::Markdown => "md",
        };
        let dialog = FileDialogOptions {
            title: format!("Export {}", export_rows_label(state)),
            file_name: Some(format!("{table}.{extension}")),
            ..Default::default()
        }
        .filter(export_rows_label(state), &[extension]);
        tx.save_file(dialog, move |state: &mut State, answer, _tx| {
            // Confirmed Save authorizes the captured snapshot independently of
            // subsequent tab navigation. Only tab-local feedback is fenced.
            let current = export_completion_is_current(state, generation, route, &context);
            match answer {
                Ok(Some(path)) => match write_export_with(&path, &content, |path, bytes| {
                    std::fs::write(path, bytes)
                }) {
                    Ok(()) if current => {
                        state.status = export_success_status(state, "exported");
                        state.export_open = false;
                        toast_export_succeeded(state);
                    }
                    Err(_) if current => {
                        set_selected_export_error(state, EXPORT_WRITE_FAILURE_MESSAGE.into());
                        toast_export_failed(state);
                    }
                    _ => {}
                },
                Ok(None) => {}
                Err(error) if current => set_selected_export_error(
                    state,
                    format!("Could not open export dialog: {error}"),
                ),
                Err(_) => {}
            }
        });
        return;
    };
    std::thread::spawn(move || {
        let result = grid::GridState::render_export_snapshot(&page, &selected, format, &options);
        handle.update(move |state, tx| {
            if !export_completion_is_current(state, generation, route, &context) {
                return;
            }
            let content = match result {
                Ok(content) => content,
                Err(error) => {
                    set_selected_export_error(
                        state,
                        format!("Could not export {}: {error:?}", export_rows_label(state)),
                    );
                    return;
                }
            };
            let extension = match format {
                grid::TypedExportFormat::Csv => "csv",
                grid::TypedExportFormat::Json => "json",
                grid::TypedExportFormat::JsonLines => "jsonl",
                grid::TypedExportFormat::InsertSql => "sql",
                grid::TypedExportFormat::Markdown => "md",
            };
            let options = FileDialogOptions {
                title: format!("Export {}", export_rows_label(state)),
                file_name: Some(format!("{table}.{extension}")),
                ..Default::default()
            }
            .filter(export_rows_label(state), &[extension]);
            tx.save_file(
                options,
                move |state: &mut State, answer, _tx| match answer {
                    Ok(Some(path)) => {
                        let Some(handle) =
                            ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone()))
                        else {
                            return;
                        };
                        std::thread::spawn(move || {
                            let result = write_export_with(&path, &content, |path, bytes| {
                                std::fs::write(path, bytes)
                            });
                            handle.update(move |state, _| {
                                if export_completion_is_current(state, generation, route, &context)
                                {
                                    match result {
                                        Ok(()) => {
                                            state.status = export_success_status(state, "exported");
                                            state.export_open = false;
                                            toast_export_succeeded(state);
                                        }
                                        Err(_) => {
                                            set_selected_export_error(
                                                state,
                                                EXPORT_WRITE_FAILURE_MESSAGE.into(),
                                            );
                                            toast_export_failed(state);
                                        }
                                    }
                                }
                            });
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if export_completion_is_current(state, generation, route, &context) {
                            set_selected_export_error(
                                state,
                                format!("Could not open export dialog: {error}"),
                            );
                        }
                    }
                },
            );
        });
    });
}

fn inspector_width(width: f32) -> f32 {
    if width.is_finite() && width > 0.0 {
        width.clamp(280.0, 520.0)
    } else {
        280.0
    }
}

fn cell_editor_size(width: f32, height: f32) -> (f32, f32) {
    let width = if width.is_finite() && width > 0.0 {
        width.clamp(520.0, 860.0)
    } else {
        700.0
    };
    let height = if height.is_finite() && height > 0.0 {
        height.clamp(380.0, 580.0)
    } else {
        500.0
    };
    (width, height)
}

fn cell_editor_resize_handle(width: f32, height: f32) -> El {
    rune::el()
        .key("cell-editor-resize-handle")
        .absolute(width - 18.0, height - 18.0)
        .w(18.0)
        .h(18.0)
        .cursor(Cursor::ResizeColumn)
        .help("Drag to resize cell details")
        .child(
            rune::el()
                .absolute(5.0, 13.0)
                .w(10.0)
                .h(1.0)
                .fill(theme::color(theme::PAPER).alpha(0.4)),
        )
        .child(
            rune::el()
                .absolute(13.0, 5.0)
                .w(1.0)
                .h(10.0)
                .fill(theme::color(theme::PAPER).alpha(0.4)),
        )
        .on_drag(|s: &mut State, drag: &mut Drag, tx: &mut Tx| {
            tx.instant();
            match drag.phase {
                Phase::Down => {
                    s.cell_editor_resize_start =
                        Some(cell_editor_size(s.cell_editor_width, s.cell_editor_height));
                }
                Phase::Move => {
                    if let Some((width, height)) = s.cell_editor_resize_start {
                        (s.cell_editor_width, s.cell_editor_height) =
                            cell_editor_size(width + drag.dx, height + drag.dy);
                    }
                }
                Phase::Up => s.cell_editor_resize_start = None,
            }
        })
}

fn inspector_divider(width: f32, kit: &rune_kit::Kit) -> El {
    rune::el()
        .key("row-inspector-divider")
        .w(7.0)
        .h_full()
        .cursor(Cursor::ResizeColumn)
        .fill(kit.c.border_muted)
        .help("Drag to resize row details")
        .on_drag(move |state: &mut State, drag: &mut Drag, tx: &mut Tx| {
            tx.instant();
            match drag.phase {
                Phase::Down => {
                    drag.data = if state.inspector_width > 0.0 {
                        inspector_width(state.inspector_width)
                    } else {
                        inspector_width(width)
                    }
                }
                Phase::Move => state.inspector_width = inspector_width(drag.data - drag.dx),
                _ => {}
            }
        })
}

#[allow(dead_code)] // legacy eager renderer replaced by the virtualized tree; kept for reference
fn inspector_json_node(
    value: &grid::inspector::json::JsonValue,
    label: &str,
    path: &str,
    depth: usize,
    rendered_nodes: &mut usize,
    kit: &rune_kit::Kit,
) -> El {
    *rendered_nodes += 1;
    let indent = (depth as f32 * 14.0).min(84.0);
    let line = row()
        .key(format!("row-inspector-json-node-{path}"))
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .pl(indent)
        .child(
            text(label.to_owned())
                .max_w(90.0)
                .min_w(0.0)
                .truncate()
                .font(kit.ty.small)
                .color(kit.c.info.fg),
        )
        .child(
            text(value.leaf_value())
                .grow(1.0)
                .min_w(0.0)
                .font(kit.ty.small.mono())
                .color(match value {
                    grid::inspector::json::JsonValue::String(_) => kit.c.success.fg,
                    grid::inspector::json::JsonValue::Number(_) => kit.c.warning.fg,
                    grid::inspector::json::JsonValue::Boolean(_)
                    | grid::inspector::json::JsonValue::Null => kit.c.danger.fg,
                    _ => kit.c.text_base,
                })
                .truncate(),
        );
    let mut node = col().w_full().min_w(0.0).child(line);
    if depth >= 32 || *rendered_nodes >= 1_000 {
        return node;
    }
    match value {
        grid::inspector::json::JsonValue::Object(members) => {
            for member in members {
                if *rendered_nodes >= 1_000 {
                    break;
                }
                let child_path = format!(
                    "{path}/{}",
                    member.key.replace('~', "~0").replace('/', "~1")
                );
                node = node.child(inspector_json_node(
                    &member.value,
                    &member.key,
                    &child_path,
                    depth + 1,
                    rendered_nodes,
                    kit,
                ));
            }
        }
        grid::inspector::json::JsonValue::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if *rendered_nodes >= 1_000 {
                    break;
                }
                let child_path = format!("{path}/{index}");
                node = node.child(inspector_json_node(
                    item,
                    &format!("[{index}]"),
                    &child_path,
                    depth + 1,
                    rendered_nodes,
                    kit,
                ));
            }
        }
        _ => {}
    }
    node
}

fn inspector_toggle_tree(state: &mut State, column_name: String) {
    let Some(inspector) = state.inspector.as_ref() else {
        return;
    };
    let row_identity = inspector.row_identity.clone();
    let presentation = &mut state.inspector_presentation;
    if presentation.row_identity.as_deref() != Some(row_identity.as_str()) {
        presentation.row_identity = Some(row_identity);
        presentation.raw_columns.clear();
    }
    if !presentation.raw_columns.remove(&column_name) {
        presentation.raw_columns.insert(column_name);
    }
}

fn inspector_shows_raw(state: &State, column_name: &str) -> bool {
    let presentation = &state.inspector_presentation;
    presentation
        .row_identity
        .as_deref()
        .zip(
            state
                .inspector
                .as_ref()
                .map(|row| row.row_identity.as_str()),
        )
        .is_some_and(|(owner, current)| owner == current)
        && presentation.raw_columns.contains(column_name)
}

/// Fields a Page Up/Down moves the roving inspector cursor.
const INSPECTOR_PAGE_FIELDS: usize = 10;

/// Cell indices the row filter shows, in display order.
fn inspector_visible_columns(state: &State) -> Vec<usize> {
    let Some(inspector) = state.inspector.as_ref() else {
        return Vec::new();
    };
    let needle = state.inspector_filter.text.trim().to_lowercase();
    inspector
        .cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| grid::inspector::matches_filter(cell, &needle))
        .map(|(column, _)| column)
        .collect()
}

/// Keys of one roving inspector field. Up, Down, Home and End record the move
/// and let Rune's focus group make it; the rest are the field's own actions.
fn inspector_field_key(
    state: &mut State,
    column: usize,
    event: &rune::KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some(row_index) = state
        .inspector
        .as_ref()
        .map(|inspector| inspector.row_index)
    else {
        return false;
    };
    let row_identity = state
        .inspector
        .as_ref()
        .map(|inspector| inspector.row_identity.clone())
        .unwrap_or_default();
    let visible = inspector_visible_columns(state);
    let Some(position) = visible.iter().position(|index| *index == column) else {
        return false;
    };
    let mods = event.mods;
    if mods.cmd && !mods.shift && !mods.alt && !mods.ctrl && event.is_command('c') {
        // A real text selection in the value keeps the system copy.
        if tx.text_selection().is_some() {
            return false;
        }
        copy_inspector_field(state, row_index, column, tx);
        return true;
    }
    if mods.cmd || mods.ctrl || mods.alt || mods.logo {
        return false;
    }
    match &event.key {
        rune::Key::Up | rune::Key::Down => {
            let next = if matches!(event.key, rune::Key::Up) {
                position.saturating_sub(1)
            } else {
                (position + 1).min(visible.len() - 1)
            };
            state
                .inspector_presentation
                .set_field(&row_identity, visible[next]);
            false
        }
        rune::Key::Home | rune::Key::End => {
            let next = if matches!(event.key, rune::Key::Home) {
                0
            } else {
                visible.len() - 1
            };
            state
                .inspector_presentation
                .set_field(&row_identity, visible[next]);
            false
        }
        rune::Key::PageUp | rune::Key::PageDown => {
            let next = if matches!(event.key, rune::Key::PageUp) {
                position.saturating_sub(INSPECTOR_PAGE_FIELDS)
            } else {
                (position + INSPECTOR_PAGE_FIELDS).min(visible.len() - 1)
            };
            state
                .inspector_presentation
                .set_field(&row_identity, visible[next]);
            tx.focus(format!("row-inspector-field-{}", visible[next]), false);
            true
        }
        rune::Key::Enter => {
            copy_inspector_field(state, row_index, column, tx);
            true
        }
        rune::Key::Text(typed) if typed == " " => {
            let Some(cell) = state
                .inspector
                .as_ref()
                .and_then(|inspector| inspector.cells.get(column))
            else {
                return false;
            };
            if cell.cached_json_tree.is_none() {
                return true;
            }
            let column_name = cell.column_name.clone();
            inspector_toggle_tree(state, column_name);
            true
        }
        _ => false,
    }
}

/// The Raw | JSON switch. Its segments are pointer-only: Space on the roving
/// field toggles the same presentation, so a JSON column adds no Tab stop.
fn inspector_format_toggle(
    shows_raw: bool,
    column_name: String,
    row_index: usize,
    column: usize,
    kit: &rune_kit::Kit,
) -> El {
    let segment = |index: usize, label: &'static str, on: bool| {
        let column_name = column_name.clone();
        let mut segment = row()
            .key(format!("segment{index}"))
            .role("radio")
            .label(label)
            .position_in_set(index + 1, 2)
            .focusable(false)
            .grow(1.0)
            .shrink()
            .h(24.0)
            .px(10.0)
            .center()
            .radius(5.0)
            .child(text(label).font(kit.ty.small).color(if on {
                kit.c.text_base
            } else {
                kit.c.text_muted
            }))
            .on_press_tx(move |state: &mut State, _tx: &mut Tx| {
                let want_raw = index == 0;
                if inspector_shows_raw(state, &column_name) != want_raw {
                    inspector_toggle_tree(state, column_name.clone());
                }
            });
        if on {
            segment = segment.fill(kit.c.bg_base);
        }
        segment
    };
    row()
        .key(format!("row-inspector-tree-toggle-{row_index}-{column}"))
        .role("radiogroup")
        .label("Value format")
        .h(26.0)
        .gap(1.0)
        .radius(6.0)
        .fill(kit.c.layer_01)
        .child(segment(0, "Raw", shows_raw))
        .child(segment(1, "JSON", !shows_raw))
}

/// Row-stepping glyphs; the theme ships only the down chevron.
static CHEVRON_UP: rune::Icon = rune::Icon {
    name: "chevron-up",
    view: 16.0,
    body: r#"<path d="M5 9.5L8 6.5L11 9.5" stroke="currentColor"/>"#,
};
static CHEVRON_DOWN: rune::Icon = rune::Icon {
    name: "chevron-down",
    view: 16.0,
    body: r#"<path d="M5 6.5L8 9.5L11 6.5" stroke="currentColor"/>"#,
};

fn row_inspector(s: &State, inspector: &grid::inspector::InspectorRow, kit: &rune_kit::Kit) -> El {
    let width = inspector_width(s.inspector_width);
    let row_index = inspector.row_index;
    let mut panel = col()
        .key("row-inspector")
        .role("complementary")
        .w(width)
        .h_full()
        .min_h(0.0)
        .focus_return("browse-grid")
        .fill(kit.c.bg_base);

    let footer_previous = inspector_walk_button(kit, -1, &CHEVRON_UP, "Previous", row_index == 0);
    let footer_next = inspector_walk_button(
        kit,
        1,
        &CHEVRON_DOWN,
        "Next",
        row_index + 1 >= s.grid.row_count(),
    );
    let copy_row = IconButton::new(&rune_theme_opencode::icons::COPY)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(rune_kit::ControlSize::Small)
        .label("Copy JSON")
        .help("Copy the whole row as JSON")
        .on_press_tx(move |state: &mut State, tx: &mut Tx| copy_inspector_row(state, row_index, tx))
        .build(kit);
    let close = IconButton::new(&rune_theme_opencode::icons::CLOSE)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(rune_kit::ControlSize::Small)
        .label("Close")
        .help("Close row details")
        .on_press(reset_row_detail_state)
        .build(kit);
    panel = panel.child(
        row()
            .key("row-inspector-header")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .center_y()
            .child(inspector_walk_button(
                kit,
                -1,
                &CHEVRON_UP,
                "Previous row",
                row_index == 0,
            ))
            .child(inspector_walk_button(
                kit,
                1,
                &CHEVRON_DOWN,
                "Next row",
                row_index + 1 >= s.grid.row_count(),
            ))
            .child(spacer())
            .child(copy_row)
            .child(close),
    );
    panel = panel.child(el().h(1.0).w_full().fill(kit.c.border_muted));

    let needle = s.inspector_filter.text.trim().to_lowercase();
    let total_fields = inspector.cells.len();
    let visible_total = inspector
        .cells
        .iter()
        .filter(|cell| grid::inspector::matches_filter(cell, &needle))
        .count();
    let filter = TextInput::new(&s.inspector_filter)
        .placeholder("Filter columns or values")
        .label("Filter row fields")
        .width(None)
        .on_edit(|state: &mut State| &mut state.inspector_filter)
        .on_key(escape_text_input)
        .build(kit)
        .key("row-inspector-filter")
        .grow(1.0)
        .min_w(0.0);
    let mut filter_row = row()
        .w_full()
        .px(12.0)
        .py(7.0)
        .gap(6.0)
        .center_y()
        .child(icon(kit.glyph.search, 11.0).color(kit.c.text_muted))
        .child(filter);
    if !needle.is_empty() {
        filter_row = filter_row
            .child(
                text(format!("{visible_total} of {total_fields}"))
                    .font(kit.ty.small.mono())
                    .color(kit.c.text_muted),
            )
            .child(
                Button::new("Clear")
                    .variant(ButtonVariant::Ghost)
                    .control_size(rune_kit::ControlSize::Small)
                    .help("Clear column filter")
                    .on_press(|state: &mut State| {
                        state.inspector_filter = TextEdit::new(String::new())
                    })
                    .build(kit),
            );
    }
    panel = panel.child(filter_row);
    panel = panel.child(el().h(1.0).w_full().fill(kit.c.border_muted));

    // The viewport's key carries only the filter, so walking rows keeps the
    // current scroll level: a value you are monitoring stays where it was.
    // Changing the filter starts at the top instead.
    let mut fields = col()
        .key(format!("row-inspector-fields-scroll-{needle}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(0.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(16.0);
    // One roving group: Tab visits the fields once, then Up/Down walk them.
    // Every per-field control below is pointer-only and reached through the
    // field's own keys, so a wide row never multiplies Tab stops.
    let visible_columns: Vec<usize> = inspector
        .cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| grid::inspector::matches_filter(cell, &needle))
        .map(|(column, _)| column)
        .collect();
    let remembered = s.inspector_presentation.field_for(&inspector.row_identity);
    let selected_field = if visible_columns.contains(&remembered) {
        remembered
    } else {
        visible_columns.first().copied().unwrap_or(0)
    };
    fields = fields.role("list").label("Row fields").focus_group();
    let mut visible_count = 0usize;
    for (column, cell) in inspector.cells.iter().enumerate() {
        if !grid::inspector::matches_filter(cell, &needle) {
            continue;
        }
        visible_count += 1;
        let is_null = cell.value.is_none();
        let (value, value_color) = match cell
            .value
            .as_deref()
            .map(|raw| cell.rendered_value.as_deref().unwrap_or(raw))
        {
            None => ("NULL".to_owned(), kit.c.text_muted),
            Some(value) if cell.truncated => (
                // One truncation note only: this ellipsis plus the caption
                // below, never a second sentence inside the value.
                format!("{}…", value.chars().take(160).collect::<String>()),
                kit.c.text_muted,
            ),
            Some(value) => (value.to_owned(), kit.c.text_base),
        };
        let value_font = if matches!(
            cell.value_style,
            grid::inspector::InspectorValueStyle::BooleanTrue
                | grid::inspector::InspectorValueStyle::BooleanFalse
        ) {
            kit.ty.body_medium.mono()
        } else if is_null {
            kit.ty.body.mono().italic()
        } else {
            kit.ty.body.mono()
        };
        // Field actions rest faint so a focus ring is never hidden in a fully
        // transparent subtree; hover or keyboard focus reveals them fully.
        let copy = IconButton::new(&rune_theme_opencode::icons::COPY)
            .variant(IconButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label("Copy value")
            .help("Copy this value")
            .on_press_tx(move |state: &mut State, tx: &mut Tx| {
                copy_inspector_field(state, row_index, column, tx)
            })
            .build(kit)
            .key(format!("row-inspector-copy-{row_index}-{column}"))
            // Pointer-only: the field's own Enter and Cmd-C do this by keyboard.
            .focusable(false)
            .group_opacity(0.35, 1.0);
        let capture = IconButton::new(&rune_theme_opencode::icons::PLUS_SMALL)
            .variant(IconButtonVariant::Ghost)
            .control_size(rune_kit::ControlSize::Small)
            .label("Add to scratchpad")
            .help("Add this raw cell to the scratchpad")
            .disabled(cell.truncated)
            .on_press(move |state: &mut State| {
                navigation_host::capture_inspector_cell(state, row_index, column)
            })
            .build(kit)
            .key(format!("row-inspector-capture-{row_index}-{column}"))
            .focusable(false)
            .group_opacity(0.35, 1.0);
        use grid::inspector::InspectorValueStyle;
        let json_tree = cell.cached_json_tree.as_ref();
        let shows_raw = json_tree.is_some() && inspector_shows_raw(s, &cell.column_name);
        let tint_dot = match cell.value_style {
            InspectorValueStyle::BooleanTrue => Some(kit.c.success.fg),
            InspectorValueStyle::BooleanFalse => Some(kit.c.danger.fg),
            _ => None,
        };
        let mode_control = json_tree.map(|_| {
            inspector_format_toggle(shows_raw, cell.column_name.clone(), row_index, column, kit)
        });
        let pk_chip = cell.is_primary_key.then(|| {
            Badge::new("PK")
                .build(kit)
                .key(format!("row-inspector-pk-{column}"))
        });
        let mode_chip = cell.mode_label.as_ref().map(|label| {
            text(label.clone())
                .font(kit.ty.small.mono())
                .color(kit.c.text_muted)
                .key(format!("row-inspector-mode-{column}"))
        });
        let formatted = (json_tree.is_some() && !shows_raw)
            .then(|| cell.value.as_deref())
            .flatten()
            .and_then(|raw| grid::inspector::json::formatted_json(raw, kit));
        let presentation = if let Some((pretty, spans)) = formatted {
            let body = text(pretty)
                .key(format!("row-inspector-json-text-{column}"))
                .spans(spans)
                .font(kit.ty.body.mono())
                .color(kit.c.text_base)
                .w_full()
                .min_w(0.0)
                .wrap()
                .wrap_anywhere()
                .selectable(true)
                .selection_color(theme::selection(kit));
            col()
                .key(format!("row-inspector-json-view-{column}"))
                .w_full()
                .min_w(0.0)
                .max_h(280.0)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(12.0)
                .child(body)
        } else {
            let mut value_row = row().w_full().min_w(0.0).gap(6.0).center_y();
            if let Some(color) = tint_dot {
                value_row = value_row.child(el().w(7.0).h(7.0).radius(4.0).fill(color));
            }
            if let Some(mode) = mode_chip {
                value_row = value_row.child(mode);
            }
            let missing_marker = grid::inspector::missing_value_label(cell.value.as_deref());
            value_row = match missing_marker {
                // Same marker as the grid: NULL is italic, "" is quoted, both
                // sit on a faint chip so neither reads as an ordinary value.
                Some(marker) => value_row.child(
                    row()
                        .radius(3.0)
                        .px(5.0)
                        .py(1.0)
                        .fill(kit.alpha(kit.c.text_muted, 0.12))
                        .child(
                            text(marker)
                                .key(format!("row-inspector-value-text-{column}"))
                                .font(value_font)
                                .color(kit.c.text_muted),
                        ),
                ),
                None => value_row.child(
                    text(value)
                        .key(format!("row-inspector-value-text-{column}"))
                        .font(value_font)
                        .color(value_color)
                        .min_w(0.0)
                        .wrap()
                        .wrap_anywhere()
                        .grow(1.0)
                        .selectable(true)
                        .selection_color(theme::selection(kit)),
                ),
            };
            col()
                .key(format!("row-inspector-value-{column}"))
                .w_full()
                .min_w(0.0)
                .max_h(160.0)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(12.0)
                .child(value_row)
        };
        let mut header_row = row().w_full().min_w(0.0).gap(2.0).center_y().child(
            text(cell.column_name.clone())
                .key(format!("row-inspector-column-name-{column}"))
                .truncate_middle()
                .min_w(120.0)
                .font(kit.ty.text_small_medium)
                .color(kit.c.text_muted)
                .selectable(true)
                .selection_color(theme::selection(kit)),
        );
        if let Some(chip) = pk_chip {
            header_row = header_row.child(chip);
        }
        header_row = header_row.child(spacer()).child(capture).child(copy);
        // The mode switch gets its own right-aligned line: at the 280 px
        // minimum width it does not fit beside the name, badge and actions.
        let mode_row =
            mode_control.map(|control| row().w_full().min_w(0.0).justify_end().child(control));

        let mut caption_area = col().w_full().min_w(0.0).gap(2.0);
        if let Some(secondary) = cell.secondary_text.as_deref() {
            caption_area = caption_area.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(text("DB").font(kit.ty.mono).color(kit.c.text_muted))
                    .child(
                        text(secondary.to_owned())
                            .key(format!("row-inspector-db-{column}"))
                            .truncate_middle()
                            .font(kit.ty.mono)
                            .color(kit.c.text_muted)
                            .selectable(true)
                            .selection_color(theme::selection(kit)),
                    ),
            );
        }
        if cell.truncated {
            caption_area = caption_area.child(
                text("Showing a bounded preview; copying loads the full value")
                    .font(kit.ty.text_xsmall)
                    .color(kit.c.text_muted),
            );
        }
        let has_caption = cell.secondary_text.is_some() || cell.truncated;
        let mut field = col()
            .key(format!("row-inspector-field-{column}"))
            .role("listitem")
            .w_full()
            .min_w(0.0)
            .gap(3.0)
            .px(12.0)
            .py(7.0)
            .selection_group(true)
            .hover_group()
            .focusable(true)
            .focus_selected(column == selected_field)
            .focus_fill(kit.alpha(kit.c.bg_accent, 0.12))
            .on_key(
                move |state: &mut State, event: &rune::KeyEvent, tx: &mut Tx| {
                    inspector_field_key(state, column, event, tx)
                },
            )
            .child(header_row);
        if let Some(mode_row) = mode_row {
            field = field.child(mode_row);
        }
        field = field.child(presentation);
        if has_caption {
            field = field.child(caption_area);
        }
        fields = fields.child(field);
        if visible_count < visible_total {
            fields = fields.child(el().h(1.0).w_full().fill(kit.c.border_muted));
        }
    }
    if visible_count == 0 {
        fields = fields.child(
            col().w_full().grow(1.0).center().child(
                text("No columns match")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            ),
        );
    }
    panel = panel.child(
        col()
            .key("row-inspector-fields")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(kit.scroll_bar(fields).grow(1.0).min_h(0.0)),
    );
    panel = panel.child(el().h(1.0).w_full().fill(kit.c.border_muted));
    panel.child(
        row()
            .key("row-inspector-footer")
            .w_full()
            .h(38.0)
            .padding(8.0)
            .center_y()
            .gap(4.0)
            .child(footer_previous.key("row-inspector-footer-walk-previous"))
            .child(text("Walk rows").font(kit.ty.small).color(kit.c.text_muted))
            .child(spacer())
            .child(footer_next.key("row-inspector-footer-walk-next")),
    )
}

fn walk_inspector_row(s: &mut State, delta: isize) {
    let Some(current) = s.inspector.as_ref().map(|inspector| inspector.row_index) else {
        return;
    };
    let target = current
        .saturating_add_signed(delta)
        .min(s.grid.row_count().saturating_sub(1));
    s.inspector = grid::inspector::inspect_row(&s.grid, target);
    let Some(identity) = s.grid.row_identity_at(target).map(str::to_owned) else {
        return;
    };
    s.grid.table_state_mut().select(identity);
}

/// Walk control that mirrors the arrow-key shortcut and stays clickable.
fn inspector_walk_button(
    kit: &rune_kit::Kit,
    delta: isize,
    icon: &'static rune::Icon,
    label: &str,
    disabled: bool,
) -> El {
    IconButton::new(icon)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(rune_kit::ControlSize::Small)
        .label(label)
        .help(label)
        .disabled(disabled)
        .on_press(move |state: &mut State| walk_inspector_row(state, delta))
        .build(kit)
        .key(if delta < 0 {
            "row-inspector-walk-previous"
        } else {
            "row-inspector-walk-next"
        })
}

fn open_grid_cell(s: &mut State, row: usize, column: usize, _tx: &mut Tx) {
    let (row, column) = s
        .grid
        .take_pending_cell_activation()
        .unwrap_or((row, column));
    cell_host::open(s, row, column);
}

/// Clipboard bytes for a raw cell value. Swift's row-detail copy canonicalizes
/// tree-eligible JSON with `compactJSONForSave`; compact any value that parses
/// as JSON so both platforms paste identical bytes. Plain values are preserved.
fn canonicalize_copy_value(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(parsed) => serde_json::to_string(&parsed).unwrap_or_else(|_| raw.to_owned()),
        Err(_) => raw.to_owned(),
    }
}

/// Clipboard payload for a fully resolved inspector field. Every value that
/// parses as JSON is compacted to the bytes Swift pastes via
/// `compactJSONForSave`, regardless of tree eligibility, so copying the raw
/// database bytes here would paste a different string on each platform.
fn inspector_field_copy_value(cell: &grid::inspector::InspectorCell) -> Option<String> {
    cell.value.as_deref().map(canonicalize_copy_value)
}

fn copy_inspector_field(s: &mut State, row: usize, column: usize, tx: &mut Tx) {
    let resolved = s
        .inspector
        .as_ref()
        // Identity is the stale-row guard: a complete cell for the exact row
        // stays copyable while a fresh values read is in flight.
        .filter(|i| {
            i.row_index == row && Some(i.row_identity.as_str()) == s.grid.row_identity_at(row)
        })
        .and_then(|i| i.cells.get(column))
        .filter(|c| !c.truncated);
    let value = if let Some(cell) = resolved {
        inspector_field_copy_value(cell)
    } else {
        if s.grid.cell_is_truncated(row, column) {
            if !full_value_copy::begin_inspector(
                s,
                row,
                Some(column),
                full_value_copy::Request::InspectorField(row, column),
            ) {
                s.error = Some("Copy blocked: this field is only a truncated preview".into());
            }
            return;
        }
        s.grid
            .raw_cell_value(row, column)
            .map(canonicalize_copy_value)
    };
    tx.copy(value.as_deref().unwrap_or("NULL"));
    s.error = None;
    s.status = if value.is_some() {
        "Field copied"
    } else {
        "NULL copied"
    }
    .into();
    toast_copy_done(
        s,
        if value.is_some() {
            "Field copied"
        } else {
            "NULL copied"
        },
    );
}

fn copy_inspector_row(s: &mut State, row: usize, tx: &mut Tx) {
    match inspector_row_json_resolved(
        &s.grid,
        row,
        s.inspector
            .as_ref()
            .filter(|_| inspector_dispatch::values_current(s)),
    ) {
        Ok(json) => {
            tx.copy(json);
            s.error = None;
            s.status = "Row copied as JSON".into();
        }
        Err(message) => {
            if !full_value_copy::begin_inspector(
                s,
                row,
                None,
                full_value_copy::Request::InspectorRow(row),
            ) {
                s.error = Some(message.into());
            }
        }
    }
}

#[cfg(test)]
fn inspector_row_json(grid: &grid::GridState, row: usize) -> Result<String, &'static str> {
    inspector_row_json_resolved(grid, row, None)
}

fn inspector_row_json_resolved(
    grid: &grid::GridState,
    row: usize,
    resolved: Option<&grid::inspector::InspectorRow>,
) -> Result<String, &'static str> {
    let resolved = resolved.filter(|i| {
        i.row_index == row && Some(i.row_identity.as_str()) == grid.row_identity_at(row)
    });
    let columns = grid.column_metadata();
    if row >= grid.row_count() || columns.is_empty() {
        return Err("The inspected row is unavailable");
    }
    let mut object = String::from("{");
    for (index, column) in columns.iter().enumerate() {
        let cell = resolved
            .and_then(|i| i.cells.get(index))
            .filter(|c| !c.truncated);
        if cell.is_none() && grid.cell_is_truncated(row, index) {
            return Err("Copy blocked: this row contains a truncated preview");
        }
        if index > 0 {
            object.push(',');
        }
        object.push_str(
            &serde_json::to_string(&column.name).map_err(|_| "Row could not be serialized")?,
        );
        object.push(':');
        let value = cell
            .map(|c| c.value.as_deref())
            .unwrap_or_else(|| grid.raw_cell_value(row, index));
        let Some(value) = value else {
            object.push_str("null");
            continue;
        };
        let data_type = column.data_type.to_ascii_lowercase();
        let encoded = if data_type.contains("json") {
            serde_json::from_str::<serde_json::Value>(value)
                .ok()
                .and_then(|parsed| serde_json::to_string(&parsed).ok())
        } else if data_type.contains("bool") || data_type == "bit" {
            match value {
                "1" | "true" | "TRUE" => Some("true".into()),
                "0" | "false" | "FALSE" => Some("false".into()),
                _ => None,
            }
        } else if ["int", "decimal", "numeric", "float", "double", "real"]
            .iter()
            .any(|part| data_type.contains(part))
        {
            serde_json::Number::from_str(value)
                .ok()
                .map(|number| number.to_string())
        } else {
            None
        };
        object.push_str(
            &encoded
                .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())),
        );
    }
    object.push('}');
    Ok(object)
}

fn main() {
    let app = App::new(AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        scenes: APP_SCENES,
        on_key: Some(copy_shortcut),
        poll: Some(shell_poll),
        ..AppSpec::new("MyDBMS · Rune", (1280.0, 800.0), initial_state, view)
    })
    .titlebar(Titlebar::new(crate::theme::TITLEBAR_CENTER_Y * 2.0))
    .on_visibility(window_visibility);
    ACTIVE_HANDLE.with(|h| {
        if let Ok(mut h) = h.lock() {
            *h = Some(app.handle())
        }
    });
    if !rune::tooling::is_headless() {
        start(app.handle(), 1, 0);
    }
    // Orderly exit so the shutdown flush below and view-state Drop saves still run.
    rune::orderly_exit();
    app.run();
    flush_on_shutdown();
}

/// Flush every shutdown writer at once so the total quit budget stays near a
/// single ~2s window instead of summing each writer's own deadline. Each writer
/// keeps its own deadline internally as a fallback.
fn flush_on_shutdown() {
    std::thread::scope(|scope| {
        let settings = scope.spawn(settings_save_host::flush_settings_save);
        #[cfg(target_os = "macos")]
        let accent = scope.spawn(settings_view::appearance::flush_native_accent);
        let tabs = scope.spawn(tabs_host::flush_session_save);
        let sidebar = scope.spawn(table_sidebar_navigation::flush);

        let _ = settings.join();
        #[cfg(target_os = "macos")]
        let _ = accent.join();
        let _ = tabs.join();
        let _ = sidebar.join();
    });
}

/// Compose from the fenced Explain result. The active Browse selection and
/// outputs of earlier SQL runs are independent of this statement.
fn query_plan_prompt(state: &State, schema: Option<(String, String, String)>) -> String {
    let controller = &state.query_model.controller;
    let plan = controller.explain_plan();
    let analyze = plan.map_or(controller.explain_analyze(), |plan| plan.analyze);
    let plan_summary = plan.map_or_else(
        || "unavailable".to_owned(),
        |plan| {
            let mut headline = explain_learning::summarize(plan).headline;
            if plan.truncated {
                headline.push_str(" · Engine truncated this plan");
            }
            headline
        },
    );
    let raw = plan.and_then(crate::diagnostics::raw_plan_json);
    let mut details = vec![
        ("engine", format!("{:?}", controller.active_engine())),
        ("plan summary", plan_summary),
        (
            "plan evidence",
            if raw.is_some() {
                "Bounded projection of parsed plan operators and metrics"
            } else {
                "raw plan unavailable"
            }
            .into(),
        ),
    ];
    if let Some(context) = controller.explain_context() {
        details.push(("database", context.database.clone()));
    }
    if let Some(error) = controller.explain_error() {
        details.push(("explain error", error.to_owned()));
    }
    if let Some((database, table, ddl)) = schema {
        details.push(("schema source", format!("{database}.{table}")));
        details.push(("create table", ddl));
    } else {
        details.push((
            "schema",
            "CREATE TABLE and index definitions are unavailable".into(),
        ));
    }
    let sql = controller.explain_sql();
    crate::ai_context::build_plan_prompt(&crate::ai_context::PromptContext {
        title: "MySQL query plan review",
        sql: (!sql.is_empty()).then_some(sql),
        mode: Some(if analyze {
            "EXPLAIN ANALYZE · execution metrics"
        } else {
            "EXPLAIN · optimizer estimates"
        }),
        details,
        raw: raw.as_deref(),
        ask: crate::ai_context::PLAN_REVIEW_ASK,
    })
}

fn copy_query_plan_prompt(state: &mut State, tx: &mut Tx) {
    let controller = &state.query_model.controller;
    let schema_request = controller.explain_plan().and_then(|_| {
        let context = controller.explain_context()?;
        let (database, table) = query::query_view::sql_formatter::single_select_source(
            controller.explain_sql(),
            &context.database,
        )?;
        Some((context.profile_id.clone(), database, table))
    });
    let handle = ACTIVE_HANDLE.with(|handle| handle.lock().ok().and_then(|handle| handle.clone()));
    let (Some((profile, database, table)), Some(engine), Some(handle)) =
        (schema_request, state.engine.clone(), handle)
    else {
        finish_query_plan_copy(state, tx, None);
        return;
    };
    let generation = controller.generation();
    let tab = tabs_host::active_tab_id(state);
    state.status = "Reading the query table definition…".into();
    std::thread::spawn(move || {
        let schema = engine
            .create_table_sql(profile, database.clone(), table.clone())
            .ok()
            .map(|ddl| (database, table, ddl));
        handle.update(move |state, tx| {
            if state.route == Route::Sql
                && tabs_host::active_tab_id(state) == tab
                && state.query_model.controller.generation() == generation
            {
                finish_query_plan_copy(state, tx, schema);
            }
        });
    });
}

fn finish_query_plan_copy(
    state: &mut State,
    tx: &mut Tx,
    schema: Option<(String, String, String)>,
) {
    tx.copy(query_plan_prompt(state, schema));
    state.status = "Query plan prompt copied".into();
    state.error = None;
}

pub(crate) fn apply_startup_theme(state: &mut State, stored: Option<&str>) {
    let mode = settings::decode_theme_mode(stored).unwrap_or(settings::ThemeMode::DEFAULT);
    state.settings.settings.theme_mode = mode;
    state.settings.theme_input = mode;
}

fn shell_poll(state: &mut State, now: f64, tx: &mut Tx) -> bool {
    // The landing is the connection browser: when it appears, put the keyboard
    // on the active connection (else the first saved one) so arrows and Enter
    // work without a Tab. Focus the user already moved elsewhere is kept.
    let landing_shown = state.database.is_none() && state.route != Route::Settings;
    let landing_appeared = landing_shown && !state.landing_was_shown;
    state.landing_was_shown = landing_shown;
    if landing_appeared && tx.focused().is_none() {
        if let Some(id) = state
            .profile
            .clone()
            .or_else(|| state.profiles.first().map(|profile| profile.id.clone()))
        {
            tx.focus_when_shown(format!("connection-profile-{id}"), false);
        }
    }
    let rebuild_profile_ids = {
        let cached = &state.recent_table_profile_ids;
        cached.len() != state.profiles.len()
            || state
                .profiles
                .iter()
                .any(|profile| !cached.contains(&profile.id))
    };
    if rebuild_profile_ids {
        state.recent_table_profile_ids = state.profiles.iter().map(|p| p.id.clone()).collect();
    }
    state
        .recent_table_history
        .retain_profiles(&state.recent_table_profile_ids);
    let inspector = inspector_dispatch::poll(state);
    let diagnostics = diagnostics_dispatch::poll(state, now, tx);
    let export = complete_table_export_dispatch::poll(state, tx);
    let auto_refresh = browse_refresh_host::poll(state, now);
    dismiss_completion_on_focus_loss(state, tx.focused());
    let query_completion = query::query_completion::poll(state, now, tx);
    let settings_action = if state.settings_loaded {
        state.settings.poll_autosave(now)
    } else {
        None
    };
    if let Some(delay) = state.settings.autosave_wake_after(now) {
        if state.settings_loaded {
            tx.wake_after(delay);
        }
    }
    let settings_changed = settings_action.is_some();
    if let Some(action) = settings_action {
        settings_view::SettingsHost::dispatch_settings(state, action);
    }
    if auto_refresh && state.route == Route::Browse && state.has_page && !state.loading {
        request_auto_refresh_page(state);
    }

    let monotonic = browse_refresh_host::monotonic_now();
    // Hidden toasts keep their remaining time; showing shifts their deadlines.
    let toasts = state.window_hidden_since.is_none() && state.toasts.poll(monotonic, tx);
    let mut timing_changed = false;
    if state.loading {
        if let Some(started) = state.table_load_started_at {
            let elapsed = monotonic.saturating_sub(started).as_secs();
            if elapsed != state.table_load_elapsed_secs {
                state.table_load_elapsed_secs = elapsed;
                timing_changed = true;
            }
            tx.wake_after(Duration::from_secs(1));
        }
    }
    if state.has_page {
        if let Some(loaded) = state.page_loaded_at {
            let age = monotonic.saturating_sub(loaded);
            let label = freshness_label_for(age);
            if label != state.page_freshness_label {
                state.page_freshness_label = label;
                timing_changed = true;
            }
            tx.wake_after(freshness_wake_after(age));
        }
    }

    let usage_cleanup_due = {
        let now = browse_refresh_host::monotonic_now();
        let idle = usage_cleanup::is_idle(state);
        let scheduler = &mut state.usage_cleanup;
        scheduler.arm(now);
        let due = scheduler.poll(now, idle, false);
        if let Some(delay) = scheduler.next_wake_after(now) {
            tx.wake_after(delay);
        }
        due
    };
    if usage_cleanup_due {
        usage_cleanup::dispatch_cleanup(state);
    }

    browse_refresh_host::schedule_wake(state, tx);
    inspector
        || diagnostics
        || export
        || auto_refresh
        || settings_changed
        || query_completion
        || timing_changed
        || toasts
}

#[cfg(test)]
mod tests {
    use super::*;
    use filter_editor_view::FilterEditorHost;
    use query::query_view::QueryConsoleHost;
    use rune::{Env, Key, KeyEvent, Runtime};

    fn mounted_cell_action_view(state: &State, cx: &mut Cx<State>) -> El {
        let kit = app_kit(state, cx.system_dark());
        grid::build_with_cell_menu_actions(
            state,
            &kit,
            |_state, _column, _direction, _tx| {},
            None,
            None,
            None,
            Some(cell_menu_host::dispatch),
        )
        .key("browse-grid")
    }

    fn open_cell_action_menu(runtime: &mut Runtime<State>, column_name: &str, last_row: bool) {
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(column_name))
            .max_by(|left, right| {
                if last_row {
                    left.rect[1].total_cmp(&right.rect[1])
                } else {
                    right.rect[1].total_cmp(&left.rect[1])
                }
            })
            .expect("grid cell exists");
        let point = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.secondary_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.secondary_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
    }

    fn activate_cell_action(runtime: &mut Runtime<State>, label: &str) {
        let item = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "menuitem" && element.label.as_deref() == Some(label))
            .expect("cell action is mounted");
        let point = (item.rect[0] + 30.0, item.rect[1] + item.rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
    }

    #[test]
    fn freshness_labels_and_wake_delays_follow_visible_transitions() {
        let cases = [
            (0.0, "Updated just now", 10.0),
            (9.75, "Updated just now", 0.5),
            (10.0, "Updated 1m ago", 50.0),
            (59.0, "Updated 1m ago", 1.0),
            (59.75, "Updated 1m ago", 0.5),
            (60.0, "Updated 1m ago", 60.0),
            (119.0, "Updated 1m ago", 1.0),
            (300.0, "Updated 5m ago", 60.0),
            (3600.0, "Updated 60m ago", 60.0),
        ];
        for (secs, label, wake_secs) in cases {
            let age = Duration::from_secs_f64(secs);
            assert_eq!(freshness_label_for(age), label, "label at {secs}s");
            assert_eq!(
                freshness_wake_after(age),
                Duration::from_secs_f64(wake_secs),
                "wake delay at {secs}s"
            );
        }
    }

    #[test]
    fn mounted_host_cell_action_copies_the_clicked_nonfirst_cell_clause() {
        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        let mut runtime = Runtime::new(
            state,
            mounted_cell_action_view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        open_cell_action_menu(&mut runtime, "note", true);
        activate_cell_action(&mut runtime, "Copy as filter clause");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("`note` IS NULL")
        );
    }

    fn mounted_action_runtime() -> Runtime<State> {
        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        Runtime::new(
            state,
            mounted_cell_action_view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        )
    }

    #[test]
    fn mounted_host_cell_filter_appends_to_editor_and_applied_state() {
        let mut runtime = mounted_action_runtime();
        open_cell_action_menu(&mut runtime, "note", true);
        activate_cell_action(&mut runtime, "Filter is null");
        assert!(runtime.state.browse.filters.iter().any(
            |filter| filter.column == "note" && filter.operator == TableFilterOperator::IsNull
        ));
        assert!(runtime.state.filter_editor.draft_rows().iter().any(
            |row| row.column == "note" && row.operator == filter_editor::FilterOperator::IsNull
        ));
    }

    /// A recent-destination completion installs the navigation context and
    /// page, but (like the startup path) leaves the active tab identity at its
    /// previous value. The live grid and the cell target still belong to the
    /// newly installed page, so a double-click must open the editor.
    #[test]
    fn mounted_double_click_after_recent_destination_navigation_opens_the_cell_editor() {
        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        fixture_grid_scene(&mut state);
        state.tabs.as_mut().unwrap().active_mut().identity = tabs::TabIdentity::default();
        state.has_page = false;
        state.grid = grid::GridState::default();
        state.grid_key = None;
        assert_eq!(
            state.tabs.as_ref().unwrap().active().identity,
            tabs::TabIdentity::default(),
            "the recent-destination context is set without a navigation_changed"
        );

        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let prepared = grid::prepare_page(key.clone(), &primary_key_page(&[1001, 1002]), None)
            .expect("fixture page is valid");
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let generation = state.page_generation;
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation,
                key: key.clone(),
                presentation_key,
                displayed_request: TableBrowseInput {
                    offset: 0,
                    page_size: BrowsePageSize::TwentyFive,
                    filters: Vec::new(),
                    sort: None,
                    default_sort: None,
                },
                result: Ok((prepared, true, false, 2, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert_eq!(state.grid_key.as_deref(), Some(key.as_str()));
        assert_eq!(state.grid.table_key(), key);
        assert!(state.has_page);
        assert_eq!(
            grid_table_key(
                state.profile.as_deref().unwrap(),
                state.database.as_deref().unwrap(),
                state.table.as_deref().unwrap(),
            ),
            key
        );
        assert_eq!(
            state.tabs.as_ref().unwrap().active().identity,
            tabs::TabIdentity {
                profile_id: state.profile.clone(),
                database: state.database.clone(),
                table: state.table.clone(),
            },
            "a live page must reconcile the active tab identity"
        );
        let id_column = state.grid.column_identity_at(0).unwrap().to_owned();
        let mut runtime = Runtime::new(
            state,
            mounted_cell_action_view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&id_column))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("first row's id cell is mounted");
        let point = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        for _ in 0..12 {
            runtime.frame(1.0 / 120.0);
        }
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);

        assert!(
            runtime.state.cell_editor.is_some(),
            "double-click must open the cell editor, error = {:?}",
            runtime.state.error
        );
        assert!(runtime.state.error.is_none());
    }

    #[test]
    fn mounted_host_scratchpad_action_keeps_raw_null_and_ordered_pk_provenance() {
        let mut runtime = mounted_action_runtime();
        open_cell_action_menu(&mut runtime, "note", true);
        activate_cell_action(&mut runtime, "Add to scratchpad");
        let entry = runtime
            .state
            .scratchpad
            .entries()
            .first()
            .expect("cell captured");
        assert_eq!(entry.column_name, "note");
        assert!(entry.is_null_value);
        assert_eq!(
            entry
                .provenance
                .primary_key_values
                .iter()
                .map(|key| (key.column.as_str(), key.value.as_str()))
                .collect::<Vec<_>>(),
            [("id", "3"), ("event", "invoice.created")]
        );
    }

    #[test]
    fn startup_accent_ignores_stale_generation() {
        let mut state = State::default();
        let generation = state.startup_generation;
        state.settings.initialize_accent(Some("#B63D70"));
        let user_accent = state.settings.accent_applied.clone();

        apply_startup_accent(&mut state, generation.wrapping_add(1), Some("#00FF00"));
        assert_eq!(state.settings.accent_applied, user_accent);

        apply_startup_accent(&mut state, generation, Some("#00FF00"));
        assert_eq!(state.settings.accent_applied.as_deref(), Some("#00FF00"));
    }

    #[test]
    fn mounted_accent_projection_uses_applied_value_and_reset_without_native_preferences() {
        use rune::tooling::{headless, Args};
        fn fixture() -> State {
            let mut state = State::default();
            state.route = Route::Settings;
            state.settings.initialize_accent(Some("#B63D70"));
            state
        }
        let mut state = fixture();
        for dark in [false, true] {
            let expected = settings_view::appearance::resolved_accent(Some("#B63D70"), dark);
            assert_eq!(app_kit(&state, dark).c.text_accent, expected);
            assert_eq!(
                app_kit(&state, dark).c.text_base,
                rune_theme_opencode::kit(dark).c.text_base
            );
        }
        state.settings.accent_input = rune::TextEdit::new("#00FF00");
        assert_eq!(
            app_kit(&state, true).c.text_accent,
            settings_view::appearance::resolved_accent(Some("#B63D70"), true)
        );
        state.settings.reset_accent();
        assert_eq!(
            app_kit(&state, true).c.text_accent,
            settings_view::appearance::resolved_accent(None, true)
        );
        let directory = std::env::temp_dir().join("mydbms-mounted-accent");
        std::fs::create_dir_all(&directory).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut runtime = Runtime::new(
                fixture(),
                view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("accent-color-input")));
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("accent-color-reset")));
            std::fs::write(
                directory.join(format!("settings-{width}x{height}.tree.txt")),
                elements
                    .iter()
                    .map(|element| {
                        format!("{:?} {:?} {:?}", element.key, element.text, element.rect)
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            let path = directory.join(format!("settings-{width}x{height}.png"));
            let spec = AppSpec::new(
                "Synthetic Rune accent settings",
                (width as f32, height as f32),
                fixture,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            assert!(std::fs::metadata(path).unwrap().len() > 0);
        }
    }

    #[test]
    fn successful_page_consumes_only_the_matching_pending_recent_visit() {
        let mut state = State::default();
        state.pending_recent_visit = Some(("profile".into(), "database".into(), "table".into()));

        assert!(!take_pending_recent_visit(
            &mut state,
            "profile",
            "database",
            "other_table"
        ));
        assert!(state.pending_recent_visit.is_some());
        assert!(take_pending_recent_visit(
            &mut state, "profile", "database", "table"
        ));
        assert!(state.pending_recent_visit.is_none());
        assert!(!take_pending_recent_visit(
            &mut state, "profile", "database", "table"
        ));
    }

    #[test]
    fn mounted_control_minus_routes_to_history_and_failed_request_rolls_back() {
        let mut state = State::default();
        let mut workspace =
            tabs::TabWorkspace::new(|| ("history-tab".into(), "history-session".into()));
        workspace.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile".into()),
            database: Some("database".into()),
            table: Some("a".into()),
        };
        workspace.record_visible_table();
        workspace.active_mut().identity.table = Some("b".into());
        workspace.record_visible_table();
        workspace.active_mut().identity.table = Some("c".into());
        workspace.record_visible_table();
        state.profile = Some("profile".into());
        state.database = Some("database".into());
        state.table = Some("c".into());
        state.tabs = Some(workspace);

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        let mut back = KeyEvent {
            key: Key::Text("-".into()),
            mods: Default::default(),
        };
        back.mods.ctrl = true;
        runtime.key(back);
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.status, "Engine unavailable");
        let workspace = runtime.state.tabs.as_ref().unwrap();
        assert_eq!(workspace.active().identity.table.as_deref(), Some("c"));
        assert!(workspace.history().can_back());
    }

    #[test]
    fn stale_page_install_does_not_record_a_navigation_visit() {
        let mut state = State::default();
        let mut workspace =
            tabs::TabWorkspace::new(|| ("history-tab".into(), "history-session".into()));
        workspace.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile".into()),
            database: Some("database".into()),
            table: Some("previous".into()),
        };
        workspace.record_visible_table();
        workspace.active_mut().identity.table = Some("current".into());
        state.tabs = Some(workspace);

        navigation_host::page_installed(
            &mut state,
            "history-tab",
            "profile",
            "database",
            "stale-target",
        );
        assert!(!state.tabs.as_ref().unwrap().history().can_back());

        navigation_host::page_installed(
            &mut state,
            "history-tab",
            "profile",
            "database",
            "current",
        );
        assert_eq!(state.tabs.as_ref().unwrap().history().back_stack().len(), 1);
        assert_eq!(
            state.tabs.as_ref().unwrap().history().back_stack()[0].table,
            "previous"
        );
    }

    fn complete_export_menu_state() -> State {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        complete_table_export_dispatch::open(&mut state);
        state
    }

    fn complete_export_progress_state() -> State {
        let mut state = complete_export_menu_state();
        let token = state.complete_table_export.request().unwrap();
        let (token, _) = state
            .complete_table_export
            .destination_selected(token, std::path::PathBuf::from("/tmp/synthetic.csv"))
            .unwrap();
        state.complete_table_export.begin_worker(token).unwrap();
        state.complete_table_export.progress(
            token,
            complete_table_export::ExportProgress {
                rows: 200,
                ..Default::default()
            },
        );
        state
    }

    fn complete_export_cancelled_state() -> State {
        let mut state = complete_export_progress_state();
        complete_table_export_dispatch::cancel(&mut state);
        state
    }

    fn complete_export_background_state() -> State {
        let mut state = complete_export_progress_state();
        state.complete_table_export_ui.started_at =
            Some(std::time::Instant::now() - std::time::Duration::from_secs(42));
        complete_table_export_dispatch::move_to_background(&mut state);
        state
    }

    #[test]
    fn sidebar_open_without_saved_filters_retains_source_controls_and_bypasses_only_target() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables.push("fixture_other".into());
        let source = state.browse.clone();
        state.browse.filters = vec![TableFilterInput {
            column: "state".into(),
            operator: TableFilterOperator::Equal,
            value: Some("complete".into()),
            second_value: None,
        }];
        state.browse.sort = Some(TableSortInput {
            column: "created_at".into(),
            direction: TableSortDirection::Descending,
        });
        state.browse.local_sort_enabled = true;
        state.browse.local_sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Ascending,
        });
        state.browse.filter_draft = vec![filter_editor::FilterRowDraft {
            enabled: true,
            column: "event".into(),
            operator: filter_editor::FilterOperator::Contains,
            value: "invoice".into(),
            second_value: String::new(),
        }];
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &state.browse.filters,
            &state.browse.filter_draft,
        );
        let mut expected = state.browse.clone();
        // The stashed draft is unapplied, so its saved session records it as
        // dirty for the close confirmation; every other control is unchanged.
        expected.draft_dirty = true;

        let target = table_sidebar_host::target(&state, "fixture_other").unwrap();
        table_sidebar_host::dispatch(
            &mut state,
            target,
            Some("open-without-saved-filters"),
            &mut Tx::default(),
        );
        assert_eq!(state.table.as_deref(), Some("fixture_other"));
        assert_eq!(state.browse, browse::BrowseState::default());

        choose_table(&mut state, "fixture_events".into(), false);
        assert_eq!(state.browse, expected);
        assert_eq!(state.filter_editor.draft_rows(), expected.filter_draft);
        assert_ne!(state.browse, source);
    }

    #[test]
    fn sidebar_open_without_saved_filters_on_same_table_preserves_live_controls() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.filters = vec![TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::GreaterThan,
            value: Some("10".into()),
            second_value: None,
        }];
        state.browse.sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Descending,
        });
        state.browse.filter_draft = vec![filter_editor::FilterRowDraft {
            enabled: false,
            column: "event".into(),
            operator: filter_editor::FilterOperator::Contains,
            value: "unsaved".into(),
            second_value: String::new(),
        }];
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &state.browse.filters,
            &state.browse.filter_draft,
        );
        let mut expected = state.browse.clone();
        // Stashing records that the unapplied draft is dirty so a later close
        // can warn; every control the test cares about is unchanged.
        expected.draft_dirty = true;
        let target = table_sidebar_host::target(&state, "fixture_events").unwrap();
        table_sidebar_host::dispatch(
            &mut state,
            target,
            Some("open-without-saved-filters"),
            &mut Tx::default(),
        );
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        assert_eq!(state.browse, expected);
        assert_eq!(state.filter_editor.draft_rows(), expected.filter_draft);
        assert!(state.sidebar_bypass_target.is_none());
    }

    #[test]
    fn sidebar_export_uses_clicked_target_and_format_without_changing_browse_selection() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables.push("fixture_other".into());
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let page_generation = state.page_generation;
        let target = table_sidebar_host::target(&state, "fixture_other").unwrap();
        table_sidebar_host::dispatch(&mut state, target, Some("export-jsonl"), &mut Tx::default());
        assert_eq!(
            state.complete_table_export_ui.table.as_deref(),
            Some("fixture_other")
        );
        assert_eq!(
            state.complete_table_export.format(),
            complete_table_export_host::Format::JsonLines
        );
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        assert_eq!(state.page_generation, page_generation);
        assert_eq!(state.grid.selected_row_indices(), [1]);
    }

    fn browse_controls_state(filter_rows: usize) -> State {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        for _ in 1..filter_rows {
            state.filter_editor.add_row(&state.grid.column_metadata());
        }
        let context = row_count_host::CountContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            table: "fixture_events".into(),
            session_id: tabs_host::active_session_id(&state),
        };
        if let Some(request) = state.row_count.set_context(Some(context), vec![]) {
            let completion = request.completion(Ok(row_count_host::CountValue {
                value: 12_500,
                is_exact: false,
            }));
            state.row_count.complete_worker(completion);
        }
        state
    }

    fn browse_controls_one_filter() -> State {
        browse_controls_state(1)
    }

    fn browse_controls_three_filters() -> State {
        browse_controls_state(3)
    }

    #[test]
    fn shell_layout_controls_render_at_both_sizes() {
        use rune::tooling::{headless, Args};
        let dir = std::env::temp_dir().join(format!("mydbms-rune-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut state = browse_controls_one_filter();
            state.grid_find_visible = true;
            let mut runtime = Runtime::new(
                state,
                view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            runtime.frame(0.25);
            runtime.frame(0.5);
            let elements = runtime.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {width}x{height}"))
                    .rect
            };
            let footer = rect("browse-status-footer");
            let context_toolbar = rect("start-context-toolbar");
            let heading = rect("browse-table-heading");
            let filter = rect("browse-filter-editor");
            let grid = rect("browse-grid");
            assert!(
                heading[1] >= context_toolbar[1]
                    && heading[1] + heading[3] <= context_toolbar[1] + context_toolbar[3],
                "table heading belongs to the context breadcrumb: {heading:?} / {context_toolbar:?}"
            );
            assert!(
                heading[1] + heading[3] <= filter[1] + 1.0,
                "table heading sits above the filter editor: {heading:?} / {filter:?}"
            );
            let mut footer_controls = vec![
                "browse-find-toggle",
                "browse-grid-find",
                "browse-find-previous",
                "browse-find-next",
                "browse-find-clear",
            ];
            if width >= 1000 {
                footer_controls.push("browse-page-refresh");
            } else {
                footer_controls.push("browse-footer-overflow");
            }
            for key in footer_controls {
                let control = rect(key);
                assert!(
                    control[1] >= footer[1] && control[1] + control[3] <= footer[1] + footer[3],
                    "{key} shares the status footer row: {control:?} / {footer:?}"
                );
            }
            assert!(filter[1] >= heading[1] + heading[3]);
            assert!(grid[1] >= filter[1] + filter[3]);
            let mut shell_keys = vec![
                "browse-grid-hscroll",
                "browse-find-toggle",
                "browse-grid-find",
                "browse-actions-trigger",
                "table-context-count",
                "table-search",
            ];
            shell_keys.push(if width >= 1000 {
                "browse-page-refresh"
            } else {
                "browse-footer-overflow"
            });
            for key in shell_keys {
                let e = elements
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"));
                let scroll_footer_control = matches!(
                    key,
                    "browse-find-toggle"
                        | "browse-grid-find"
                        | "browse-find-previous"
                        | "browse-find-next"
                        | "browse-find-clear"
                        | "browse-page-refresh"
                        | "browse-actions-trigger"
                        | "browse-footer-overflow"
                );
                assert!(
                    e.rect[0] >= 0.0
                        && e.rect[1] >= 0.0
                        && (scroll_footer_control || e.rect[0] + e.rect[2] <= width as f32 + 1.0)
                        && e.rect[1] + e.rect[3] <= height as f32 + 1.0,
                    "{key}: {:?}",
                    e.rect
                );
            }
            assert!(
                elements
                    .iter()
                    .any(|e| e.text.as_deref() == Some("invoice.created")
                        && e.visible[2] > 0.0
                        && e.visible[3] > 0.0),
                "fixture row must be visible in the integrated shell"
            );
            let count = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("table-context-count"))
                .unwrap();
            let search = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("table-search"))
                .unwrap();
            assert!(count.rect[1] < search.rect[1]);
            assert!(!elements
                .iter()
                .any(|e| e.text.as_deref() == Some("New tab")));
            assert!(
                !elements
                    .iter()
                    .any(|e| e.key.as_deref() == Some("saved-tab-strip")),
                "only the mounted context tab strip should reserve a row"
            );
            std::fs::write(
                dir.join(format!("shell-{width}x{height}.tree.txt")),
                format!("{elements:#?}"),
            )
            .unwrap();
            let png = dir.join(format!("shell-{width}x{height}.png"));
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                png.to_string_lossy().into_owned(),
                "--at".into(),
                "0.5".into(),
            ]);
            headless(
                App::new(AppSpec::new(
                    "Shell",
                    (width as f32, height as f32),
                    browse_controls_one_filter,
                    view,
                ))
                .windowless(),
                args,
            );
            assert!(png.exists());
        }
    }

    fn query_timestamp_state() -> State {
        let mut state = browse_controls_one_filter();
        state.route = Route::Sql;
        let page = TablePageRecord {
            columns: Some(vec![
                TableColumnRecord {
                    name: "created_at".into(),
                    data_type: "DATETIME".into(),
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                },
                TableColumnRecord {
                    name: "updated_at".into(),
                    data_type: "DATETIME".into(),
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                },
                TableColumnRecord {
                    name: "label".into(),
                    data_type: "VARCHAR(64)".into(),
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                },
            ]),
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::DateTime,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec!["2026-01-18 09:00:00".into()],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                },
                ColumnChunk {
                    kind: ColumnKind::DateTime,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec!["2026-01-19 10:30:00".into()],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                },
                ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec!["alpha".into()],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                },
            ],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 3,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared =
            grid::prepare_page("query:timestamp-fixture", &page, None).expect("valid query page");
        state.query_grid.install_page(prepared);
        state
    }

    #[test]
    fn query_header_timestamp_override_scopes_to_one_column_and_query_identity() {
        let mut state = query_timestamp_state();
        let identity = query_timestamp_identity(&state).unwrap();
        assert_eq!(identity.table, "");
        assert!(query_header_timestamp_options(&state, "label").is_none());

        let options = query_header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(options.mode, state.settings.settings.default_timestamp_mode);
        assert!(options.use_global_default);
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &options.context,
            grid::HeaderTimestampAction::Raw,
            &mut Tx::default(),
        );
        assert_eq!(
            state
                .timestamp_overrides
                .get(&timestamp_controls_host::key(&identity, "created_at")),
            Some(&settings::TimestampDisplayMode::Raw)
        );
        assert_eq!(state.timestamp_overrides.len(), 1);
        let overridden = query_header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(overridden.mode, settings::TimestampDisplayMode::Raw);
        assert!(!overridden.use_global_default);

        let other = query_header_timestamp_options(&state, "updated_at").unwrap();
        assert_eq!(other.mode, state.settings.settings.default_timestamp_mode);
        assert!(other.use_global_default);
        let browse = header_timestamp_options(&state, "created_at").unwrap();
        assert!(browse.use_global_default);
    }

    #[test]
    fn retained_query_tab_timestamp_override_is_scoped_to_its_own_database() {
        fn timestamp_grid() -> grid::GridState {
            let page = TablePageRecord {
                columns: Some(vec![TableColumnRecord {
                    name: "created_at".into(),
                    data_type: "DATETIME".into(),
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                }]),
                column_chunks: vec![ColumnChunk {
                    kind: ColumnKind::DateTime,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec!["2026-01-18 09:00:00".into()],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                }],
                offset: 0,
                page_size: 100,
                has_more: false,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: false,
                row_count: 1,
                column_count: 1,
                schema_generation: 1,
                effective_sort: None,
            };
            let prepared = grid::prepare_page("query:timestamp-tab", &page, None).unwrap();
            let mut grid_state = grid::GridState::default();
            grid_state.install_page(prepared);
            grid_state
        }

        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        let tabs = state.tabs.as_mut().unwrap();
        let first_id = tabs.active().id.clone();
        tabs.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile-a".into()),
            database: Some("tenant-a".into()),
            table: None,
        };
        let _ = tabs.add_blank(|| ("rune-tab-2".into(), "rune-tab-session-2".into()));
        let second_id = tabs.active().id.clone();
        tabs.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile-a".into()),
            database: Some("tenant-b".into()),
            table: None,
        };
        state.profiles = vec![ConnectionProfileRecord {
            id: "profile-a".into(),
            name: "Fixture".into(),
            host: "fixture.invalid".into(),
            port: 3306,
            username: "fixture".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: Some("tenant-a".into()),
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        }];
        state.profile = Some("profile-a".into());
        state.database = Some("tenant-a".into());
        state.route = Route::Sql;

        let first_identity = timestamp_controls_host::TableIdentity {
            profile_id: "profile-a".into(),
            database: "tenant-a".into(),
            table: String::new(),
        };
        timestamp_controls_host::set(
            &mut state.timestamp_overrides,
            &first_identity,
            "created_at",
            Some(settings::TimestampDisplayMode::Raw),
        );

        let default_mode = state.settings.settings.default_timestamp_mode;
        let first_modes =
            retained_query_tab_timestamp_modes(&state, &first_id, &timestamp_grid(), default_mode);
        let second_modes =
            retained_query_tab_timestamp_modes(&state, &second_id, &timestamp_grid(), default_mode);
        assert_eq!(
            first_modes,
            vec![settings::TimestampDisplayMode::Raw],
            "the override belongs to tenant-a"
        );
        assert_eq!(
            second_modes,
            vec![default_mode],
            "an override on one SQL tab must not appear on another tab's grid"
        );
        assert_ne!(first_modes, second_modes);

        let active_identity = query_timestamp_identity(&state).unwrap();
        assert_eq!(active_identity.database, "tenant-a");
    }

    #[test]
    fn query_header_timestamp_action_rejects_stale_generation_and_context() {
        let mut state = query_timestamp_state();
        let stale_options = query_header_timestamp_options(&state, "created_at").unwrap();
        next_generation(&mut state.query_generation);
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &stale_options.context,
            grid::HeaderTimestampAction::Utc,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());

        let options = query_header_timestamp_options(&state, "created_at").unwrap();
        let mut stale_schema = options.context.clone();
        stale_schema.schema_generation += 1;
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &stale_schema,
            grid::HeaderTimestampAction::Utc,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());

        let mut wrong_table = options.context.clone();
        wrong_table.table = "fixture_events".into();
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &wrong_table,
            grid::HeaderTimestampAction::Utc,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());

        state.route = Route::Browse;
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &options.context,
            grid::HeaderTimestampAction::Utc,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());
    }

    #[test]
    fn query_header_timestamp_use_global_default_clears_override() {
        let mut state = query_timestamp_state();
        let options = query_header_timestamp_options(&state, "created_at").unwrap();
        query_header_timestamp_action(
            &mut state,
            "created_at",
            &options.context,
            grid::HeaderTimestampAction::Local,
            &mut Tx::default(),
        );
        assert_eq!(state.timestamp_overrides.len(), 1);
        let overridden = query_header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(overridden.mode, settings::TimestampDisplayMode::Local);
        assert!(!overridden.use_global_default);

        query_header_timestamp_action(
            &mut state,
            "created_at",
            &overridden.context,
            grid::HeaderTimestampAction::UseGlobalDefault,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());
        let reset = query_header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(reset.mode, state.settings.settings.default_timestamp_mode);
        assert!(reset.use_global_default);
    }

    #[test]
    fn header_timestamp_callbacks_apply_and_clear_captured_column_override() {
        let mut state = browse_controls_one_filter();
        state.tabs = Some(tabs::TabWorkspace::new(|| {
            ("fixture-tab".into(), "fixture-session".into())
        }));
        let identity = timestamp_identity(&state).unwrap();
        let options = header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(options.mode, settings::TimestampDisplayMode::Relative);
        assert!(options.use_global_default);

        let mut stale_context = options.context.clone();
        stale_context.page_generation += 1;
        header_timestamp_action(
            &mut state,
            "created_at",
            &stale_context,
            grid::HeaderTimestampAction::Raw,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());

        header_timestamp_action(
            &mut state,
            "created_at",
            &options.context,
            grid::HeaderTimestampAction::Raw,
            &mut Tx::default(),
        );
        assert_eq!(
            state
                .timestamp_overrides
                .get(&timestamp_controls_host::key(&identity, "created_at")),
            Some(&settings::TimestampDisplayMode::Raw)
        );
        let overridden = header_timestamp_options(&state, "created_at").unwrap();
        assert_eq!(overridden.mode, settings::TimestampDisplayMode::Raw);
        assert!(!overridden.use_global_default);
        header_timestamp_action(
            &mut state,
            "created_at",
            &overridden.context,
            grid::HeaderTimestampAction::UseGlobalDefault,
            &mut Tx::default(),
        );
        assert!(state.timestamp_overrides.is_empty());
    }

    #[test]
    fn palette_diagnostics_action_opens_and_dismisses_palette() {
        use command_palette_view::CommandPaletteHost;
        let mut state = connections::fixture_state();
        state.palette_open = true;
        state.palette_select(
            command_palette::Item::action(command_palette::Action::OpenDiagnostics),
            false,
            &mut Tx::default(),
        );
        assert_eq!(state.route, Route::Diagnostics);
        assert!(state.diagnostics.visible);
        assert!(!state.palette_open);
        state.palette_open = true;
        state.palette_select(
            command_palette::Item::action(command_palette::Action::OpenDiagnostics),
            false,
            &mut Tx::default(),
        );
        assert_eq!(
            state.route,
            Route::Diagnostics,
            "palette open must not toggle closed"
        );
    }

    #[test]
    fn runtime_mounts_diagnostics_and_preserves_global_palette_shortcut() {
        let mut runtime = Runtime::new(
            connections::fixture_state(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        let mut mods = KeyEvent {
            key: Key::Text("d".into()),
            mods: Default::default(),
        }
        .mods;
        mods.cmd = true;
        mods.shift = true;
        runtime.key(KeyEvent {
            key: Key::Text("p".into()),
            mods,
        });
        runtime.frame(1.0 / 60.0);
        assert_ne!(
            runtime.state.route,
            Route::Diagnostics,
            "Cmd+Shift+P belongs to Diagnostics pause/resume, not opening the window"
        );
        runtime.key(KeyEvent {
            key: Key::Text("d".into()),
            mods,
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.route, Route::Diagnostics);
        assert!(runtime.state.diagnostics.visible);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("diagnostics-workspace")));

        runtime.key(KeyEvent {
            key: Key::Text("p".into()),
            mods,
        });
        runtime.frame(2.0 / 60.0);
        assert_eq!(
            runtime.state.diagnostics.confirmation,
            Some(diagnostics_host::Confirmation::Start)
        );
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(3.0 / 60.0);
        assert_eq!(runtime.state.diagnostics.confirmation, None);

        runtime.key(KeyEvent {
            key: Key::Text("k".into()),
            mods,
        });
        runtime.frame(4.0 / 60.0);
        assert_eq!(
            runtime.state.diagnostics.confirmation,
            Some(diagnostics_host::Confirmation::Clear)
        );
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(5.0 / 60.0);
        assert_eq!(runtime.state.diagnostics.confirmation, None);

        runtime.key(KeyEvent {
            key: Key::Command('k'),
            mods: Default::default(),
        });
        runtime.frame(6.0 / 60.0);
        assert!(runtime.state.palette_open);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("command-palette-overlay")));
    }

    #[test]
    fn mounted_diagnostics_copy_and_poll_lifecycle_use_dispatcher() {
        let mut state = connections::fixture_state();
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        state.diagnostics.model.state = diagnostics::CaptureState::Paused;
        state.diagnostics.model.reveal_parameters = true;
        state.diagnostics.model.events.push(diagnostics::Event {
            id: 41,
            timestamp_ms: 0,
            operation: "execute_query".into(),
            database: None,
            table: None,
            sql: "SELECT ?".into(),
            parameters: vec!["mounted-copy-value".into()],
            outcome: "Success".into(),
            duration_us: 1,
            rows: None,
            columns: None,
            bytes: None,
            error: None,
            cache: None,
            explorer_reused: None,
        });
        state.diagnostics.model.select(Some(41));

        let clipboard = rune::clipboard::memory();
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.poll = Some(diagnostics_dispatch::poll);
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        let copy = runtime
            .elements()
            .into_iter()
            .find(|element| element.text.as_deref() == Some("Copy Parameters"))
            .expect("mounted Copy Parameters button");
        let point = (
            copy.rect[0] + copy.rect[2] / 2.0,
            copy.rect[1] + copy.rect[3] / 2.0,
        );
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("1: mounted-copy-value")
        );
        runtime.state.diagnostics.model.state = diagnostics::CaptureState::Capturing;

        runtime.frame(0.25);
        assert!(runtime.state.diagnostics.last_poll_ms.is_some());
        assert!(runtime.state.diagnostics.model.loading);
        // Without an AppHandle the dispatcher must leave the poll queued for a
        // later owner drain, not strand its single-flight marker or call FFI.
        let (token, effect) = runtime
            .state
            .diagnostics
            .take_effect()
            .expect("missing-handle poll remains queued");
        assert_eq!(effect, diagnostics_host::Effect::Poll);
        assert!(runtime.state.diagnostics.restore_effect(token, effect));
        assert!(!runtime
            .state
            .diagnostics
            .should_poll_at(runtime.state.diagnostics.last_poll_ms.unwrap() + 250));

        // Complete that poll as the worker would. The mounted poll callback
        // must wait the full interval before queuing its next snapshot.
        let (token, effect) = runtime.state.diagnostics.take_effect().unwrap();
        let result =
            diagnostics_host::run_effect(&diagnostics_dispatch::AbsentApi, effect).unwrap();
        assert!(diagnostics_host::complete(
            &mut runtime.state.diagnostics,
            token,
            result
        ));
        let completed_at = runtime.state.diagnostics.last_poll_ms.unwrap();
        runtime.frame(0.10);
        assert_eq!(runtime.state.diagnostics.last_poll_ms, Some(completed_at));
        runtime.frame(0.20);
        let next_poll_at = runtime.state.diagnostics.last_poll_ms.unwrap();
        assert!(next_poll_at.saturating_sub(completed_at) >= 250);

        runtime.state.route = Route::Browse;
        runtime.frame(0.01);
        assert!(!runtime.state.diagnostics.visible);
        assert_eq!(
            runtime.state.diagnostics.model.state,
            diagnostics::CaptureState::Capturing
        );
        assert_eq!(runtime.state.diagnostics.model.events[0].id, 41);

        runtime.state.route = Route::Diagnostics;
        runtime.state.diagnostics.open();
        assert_eq!(runtime.state.diagnostics.last_poll_ms, None);
        runtime.frame(0.25);
        assert!(runtime.state.diagnostics.last_poll_ms.is_some());
        assert_eq!(
            runtime.state.diagnostics.model.state,
            diagnostics::CaptureState::Capturing
        );
        assert_eq!(runtime.state.diagnostics.model.events[0].id, 41);
    }

    fn unique_export_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "mydbms-export-{}-{}-{}",
            label,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn selected_export_writer_receives_final_utf8_and_atomically_replaces_destination() {
        let dir = unique_export_dir("atomic");
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("fixture.csv");
        std::fs::write(&destination, "old bytes").unwrap();

        let mut received = None;
        write_export_with(&destination, "a,b\r\n1,2\r\n", |path, bytes| {
            received = Some((path.to_owned(), bytes.to_vec()));
            std::fs::write(path, bytes)
        })
        .unwrap();

        let (written_path, bytes) = received.expect("writer invocation");
        assert_eq!(bytes, b"a,b\r\n1,2\r\n");
        assert_ne!(written_path, destination);
        assert!(written_path.to_string_lossy().ends_with(".partial"));
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "a,b\r\n1,2\r\n"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selected_export_write_failure_preserves_destination_and_removes_partial() {
        let dir = unique_export_dir("write-failure");
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("fixture.csv");
        std::fs::write(&destination, "original bytes").unwrap();

        let result = write_export_with(&destination, "replacement bytes", |path, bytes| {
            std::fs::write(path, &bytes[..4])?;
            Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "simulated mid-write failure",
            ))
        });

        assert!(result.is_err());
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "original bytes"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selected_export_rename_failure_preserves_destination_and_removes_partial() {
        let dir = unique_export_dir("rename-failure");
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("fixture.csv");
        std::fs::create_dir(&destination).unwrap();

        let result = write_export_with(&destination, "replacement bytes", |path, bytes| {
            std::fs::write(path, bytes)
        });

        assert!(result.is_err());
        assert!(destination.is_dir());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stale_export_completion_cannot_replace_clipboard_context() {
        let mut state = State::default();
        state.route = Route::Browse;
        state.profile = Some("profile-a".into());
        state.database = Some("db-a".into());
        state.table = Some("table-a".into());
        state.export_generation = 8;
        let captured = SelectedExportContext::capture(&state);
        assert!(!export_completion_is_current(
            &state,
            7,
            Route::Browse,
            &captured
        ));
        assert!(!export_completion_is_current(
            &state,
            8,
            Route::Sql,
            &captured
        ));
        assert!(export_completion_is_current(
            &state,
            8,
            Route::Browse,
            &captured
        ));
    }

    #[test]
    fn selected_export_completion_rejects_another_tab_with_identical_table_context() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        tabs_host::navigation_changed(&mut state);
        state.export_generation = 8;
        let captured = SelectedExportContext::capture(&state);
        assert!(export_completion_is_current(
            &state,
            8,
            state.route,
            &captured
        ));
        tabs_host::add(&mut state);
        state.route = captured.route;
        state.profile = captured.profile.clone();
        state.database = captured.database.clone();
        state.table = captured.table.clone();
        assert_eq!(state.export_generation, 8);
        assert!(!export_completion_is_current(
            &state,
            8,
            state.route,
            &captured
        ));
        // Returning to the originating tab restores its immutable export ownership.
        tabs_host::select(&mut state, &captured.tab, &mut Tx::default());
        assert!(export_completion_is_current(
            &state,
            8,
            state.route,
            &captured
        ));
    }

    fn click_menu(rt: &mut Runtime<State>, label: &str) {
        rt.frame(0.0);
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.role == "menuitem" && element.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("expected menu item {label}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    fn click_export_selected(rt: &mut Runtime<State>) {
        click_element(rt, "browse-actions-trigger");
        rt.frame(0.0);
        let label = rt
            .elements()
            .into_iter()
            .find_map(|element| {
                let label = element.label?;
                (element.role == "menuitem"
                    && label.starts_with("Export ")
                    && label.ends_with('…')
                    && label != "Export full table…")
                    .then_some(label)
            })
            .expect("export selected item");
        click_menu(rt, &label);
    }

    fn click_element(rt: &mut Runtime<State>, key: &str) {
        rt.frame(0.0);
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected visible control {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    /// Hover-revealed field actions are invisible at rest, so reveal them on a
    /// frame before pressing exactly as a person would.
    fn hover_click_element(rt: &mut Runtime<State>, key: &str) {
        rt.frame(0.0);
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected visible control {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_move(point.0, point.1);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    fn scroll_filter_to(rt: &mut Runtime<State>, key: &str) {
        for _ in 0..8 {
            rt.frame(0.0);
            if rt
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some(key))
            {
                return;
            }
            rt.wheel(500.0, 205.0, -110.0);
            rt.frame(1.0 / 60.0);
        }
    }

    fn scroll_filter_to_top(rt: &mut Runtime<State>) {
        rt.wheel(500.0, 205.0, 1200.0);
        rt.frame(1.0 / 60.0);
    }

    fn settle_worker(rt: &mut Runtime<State>) {
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(1.0 / 60.0);
        }
    }

    fn click_labeled_in(rt: &mut Runtime<State>, label: &str, path_fragment: &str) {
        rt.frame(0.0);
        let rect = rt
            .elements()
            .into_iter()
            .find(|element| {
                element.role == "button"
                    && element.label.as_deref() == Some(label)
                    && element.path.contains(path_fragment)
            })
            .unwrap_or_else(|| panic!("expected {label} button in {path_fragment}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        rt.pointer_down(point.0, point.1);
        rt.pointer_up(point.0, point.1);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn narrow_inspector_long_fields_and_json_stay_within_panel() {
        fn inspector_only(state: &State, _: &mut Cx<State>) -> El {
            row_inspector(
                state,
                state.inspector.as_ref().unwrap(),
                &rune_theme_opencode::kit(true),
            )
        }
        for width in [280.0, 380.0, 520.0] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.table = Some("long_table_name_".repeat(20));
            state.inspector_width = width;
            let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
            inspected.cells[0].column_name = "long_column_name_".repeat(12);
            inspected.cells[0].data_type = "varchar(65535)".into();
            inspected.cells[0].value = Some("long_unbroken_value".repeat(80));
            inspected.cells[0].rendered_value = None;
            inspected.cells[4].value = Some(serde_json::json!({"long_json_property_name": "synthetic_value".repeat(100), "nested": {"payload": "word".repeat(80)}}).to_string());
            inspected.cells[4].rendered_value = None;
            for cell in &mut inspected.cells {
                cell.refresh_caches();
            }
            state.inspector = Some(inspected);
            let mut rt = Runtime::new(state, inspector_only, (width, 620.0), Env::new(true, 1.0));
            rt.frame(0.0);
            for e in rt.elements() {
                if e.visible[2] <= 0.0 || e.visible[3] <= 0.0 {
                    continue;
                }
                assert!(
                    e.rect[0] >= -1.0 && e.rect[0] + e.rect[2] <= width + 1.0,
                    "inspector element overflows at {width}: {:?} {:?} {:?}",
                    e.key,
                    e.label,
                    e.rect
                );
            }
            for label in ["Copy JSON", "Close"] {
                let e = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.role == "button" && e.label.as_deref() == Some(label))
                    .expect(label);
                assert!(
                    e.visible[2] > 0.0 && e.visible[3] > 0.0,
                    "{label} must remain visible at {width}"
                );
            }
            for key in [
                "row-inspector-walk-previous",
                "row-inspector-walk-next",
                "row-inspector-footer-walk-previous",
                "row-inspector-footer-walk-next",
            ] {
                let e = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("{key} must stay mounted at {width}"));
                assert!(
                    e.visible[2] > 0.0 && e.visible[3] > 0.0,
                    "{key} must remain visible at {width}"
                );
            }
        }
    }

    fn synthetic_long_json_value() -> String {
        serde_json::json!({
            "long_property_name_for_layout_review": "synthetic value ".repeat(30),
            "nested": {"unbroken": "synthetic".repeat(25), "items": [1, 2, 3]}
        })
        .to_string()
    }

    fn long_json_inspector_fixture() -> State {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
        inspected.cells[4].value = Some(synthetic_long_json_value());
        inspected.cells[4].rendered_value = None;
        for cell in &mut inspected.cells {
            cell.refresh_caches();
        }
        state.inspector = Some(inspected);
        state.inspector_filter = TextEdit::new("payload");
        state.inspector_width = 320.0;
        state
    }

    #[test]
    fn full_view_long_json_inspector_viewport_and_bounds_at_target_sizes() {
        for (width, height) in [(900.0f32, 620.0f32), (1280.0f32, 800.0f32)] {
            let mut runtime = Runtime::new(
                long_json_inspector_fixture(),
                view,
                (width, height),
                Env::new(true, 1.0),
            );
            let clipboard = rune::clipboard::memory();
            runtime.use_clipboard(&clipboard);
            runtime.frame(0.0);
            let elements = runtime.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {width}x{height}"))
                    .rect
            };
            let grid = rect("browse-grid-hscroll");
            let panel = rect("row-inspector");
            let fields = rect("row-inspector-fields");
            let footer = rect("browse-status-footer");
            assert!(
                grid[2] > 150.0,
                "grid lost its browse width at {width}x{height}: {grid:?}"
            );
            assert!(
                grid[3] > 150.0,
                "grid lost its browse height at {width}x{height}: {grid:?}"
            );
            assert!(
                fields[3] >= 160.0,
                "useful fields viewport below 160px at {width}x{height}: {fields:?}"
            );
            assert!(
                panel[3] >= grid[3],
                "inspector should use the full workspace height at {width}x{height}: \
                 panel {panel:?} / grid {grid:?}"
            );
            assert!(
                grid[0] + grid[2] <= panel[0] + 1.0,
                "inspector overlaps the grid at {width}x{height}: {panel:?} / {grid:?}"
            );
            assert!(
                panel[0] >= 0.0 && panel[0] + panel[2] <= width + 1.0,
                "inspector overflows the window horizontally at {width}x{height}: {panel:?}"
            );
            assert!(
                panel[1] >= 0.0 && panel[1] + panel[3] <= footer[1] + 1.0,
                "inspector overflows its workspace at {width}x{height}: {panel:?} / {footer:?}"
            );
            assert!(
                fields[1] >= panel[1] && fields[1] + fields[3] <= panel[1] + panel[3] + 1.0,
                "fields viewport escapes the inspector at {width}x{height}: {fields:?} / {panel:?}"
            );
            assert!(
                footer[1] + footer[3] <= height + 1.0,
                "footer clipped at {width}x{height}: {footer:?}"
            );
            for key in [
                "row-inspector-header",
                "row-inspector-filter",
                "row-inspector-footer",
                "row-inspector-json-view-4",
                "row-inspector-json-text-4",
                "row-inspector-copy-0-4",
                "row-inspector-capture-0-4",
            ] {
                let visible = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {width}x{height}"))
                    .visible;
                assert!(
                    visible[2] > 0.0 && visible[3] > 0.0,
                    "{key} must stay visible at {width}x{height}: {visible:?}"
                );
            }
            for label in ["Copy JSON", "Close"] {
                let button = elements
                    .iter()
                    .find(|element| {
                        element.role == "button"
                            && element.label.as_deref() == Some(label)
                            && element.path.contains("row-inspector")
                    })
                    .unwrap_or_else(|| panic!("missing {label} at {width}x{height}"));
                assert!(button.visible[2] > 0.0 && button.visible[3] > 0.0);
            }

            runtime.frame(0.0);
            let copy_rect = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("row-inspector-copy-0-4"))
                .expect("mounted raw JSON copy button")
                .rect;
            let point = (
                copy_rect[0] + copy_rect[2] / 2.0,
                copy_rect[1] + copy_rect[3] / 2.0,
            );
            runtime.pointer_move(point.0, point.1);
            runtime.frame(1.0 / 60.0);
            runtime.pointer_down(point.0, point.1);
            runtime.frame(1.0 / 60.0);
            runtime.pointer_up(point.0, point.1);
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
            let expected = synthetic_long_json_value();
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some(expected.as_str()),
                "a complete inspector cell for the exact row must survive the layout change at {width}x{height}"
            );
        }
    }

    #[test]
    fn usability_long_content_pngs_use_synthetic_data() {
        use rune::tooling::{headless, Args};
        fn inspector_scene() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
            inspected.cells[4].value = Some(
                serde_json::json!({
                    "long_property_name_for_layout_review": "synthetic value ".repeat(30),
                    "nested": {"unbroken": "synthetic".repeat(25), "items": [1, 2, 3]}
                })
                .to_string(),
            );
            inspected.cells[4].rendered_value = None;
            for cell in &mut inspected.cells {
                cell.refresh_caches();
            }
            state.inspector = Some(inspected);
            state.inspector_filter = TextEdit::new("payload");
            state.inspector_width = 320.0;
            state
        }
        fn sql_scene() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            cell_host::open(&mut state, 0, 1);
            state.cell_editor.as_mut().unwrap().confirmation = Some(cell_editor::PendingCellUpdate {
                token: 1,
                sql: format!("UPDATE `fixture_events`\nSET `event` = '{}'\nWHERE `id` = 1001; -- SQL_END", "synthetic preview value ".repeat(100)),
            });
            state
        }
        let dir = std::env::temp_dir().join("mydbms-usability-long-content");
        std::fs::create_dir_all(&dir).unwrap();
        for (scene, init) in [
            ("inspector", inspector_scene as fn() -> State),
            ("sql-preview", sql_scene),
        ] {
            for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
                let stem = format!("{scene}-{width}x{height}");
                let png = dir.join(format!("{stem}.png"));
                let tree = dir.join(format!("{stem}.tree.json"));
                let args = Args::parse_from(vec![
                    "--snap".into(),
                    png.to_string_lossy().into_owned(),
                    "--tree".into(),
                    tree.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0.5".into(),
                    "--scale".into(),
                    "1".into(),
                ]);
                headless(
                    App::new(AppSpec::new(
                        "Synthetic usability review",
                        (width, height),
                        init,
                        view,
                    ))
                    .windowless(),
                    args,
                );
                assert!(png.exists() && tree.exists());
            }
        }
    }

    #[test]
    fn row_inspector_width_is_clamped_and_typed_json_respects_truncation() {
        assert_eq!(inspector_width(0.0), 280.0);
        assert_eq!(inspector_width(120.0), 280.0);
        assert_eq!(inspector_width(410.0), 410.0);
        assert_eq!(inspector_width(900.0), 520.0);
        assert_eq!(inspector_width(f32::NAN), 280.0);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let row_json = inspector_row_json(&state.grid, 0).unwrap();
        assert!(row_json.starts_with(r#"{"id":1001,"event":"invoice.created""#));
        assert!(row_json.contains(
            r#""payload":{"source":"fixture","event":"invoice.created","sequence":1001}"#
        ));
        assert_eq!(
            inspector_row_json(&state.grid, 2),
            Err("Copy blocked: this row contains a truncated preview")
        );
        assert_eq!(
            inspector_row_json(&state.grid, usize::MAX),
            Err("The inspected row is unavailable")
        );
    }

    #[test]
    fn mounted_copy_field_canonicalizes_tree_eligible_json() {
        fn inspector_fixture() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
            let cell = &mut inspected.cells[4];
            cell.value = Some(" { \"a\" : [ 1, 2 ], \"b\" : 2 } ".into());
            cell.rendered_value = cell.value.clone();
            cell.refresh_caches();
            state.inspector = Some(inspected);
            state
        }

        let mut runtime = Runtime::new(
            inspector_fixture(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-copy-0-4"))
            .expect("mounted JSON copy button")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(r#"{"a":[1,2],"b":2}"#)
        );
    }

    #[test]
    fn mounted_inspector_wraps_long_raw_value_and_keeps_it_selectable() {
        let raw = format!(
            r#"{{"entity_id":"{}","request":"{}"}}"#,
            "a".repeat(120),
            "b".repeat(260)
        );
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
        let cell = &mut inspected.cells[4];
        cell.value = Some(raw.clone());
        cell.rendered_value = Some(raw.clone());
        cell.truncated = false;
        cell.refresh_caches();
        cell.cached_json_tree = None;
        state.inspector = Some(inspected);
        state.inspector_filter = TextEdit::new("");

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let value = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-value-text-4"))
            .expect("mounted raw inspector value");
        assert_eq!(value.text.as_deref(), Some(raw.as_str()));
        assert!(
            value.rect[3] > 40.0,
            "a long raw value must wrap onto multiple lines: {:?}",
            value.rect
        );
        assert!(
            value.visible[3] < value.rect[3] - 1.0,
            "the wrapped value must be bounded by a scroll viewport: rect={:?} visible={:?}",
            value.rect,
            value.visible
        );

        let y = value.visible[1] + value.visible[3] / 2.0;
        runtime.pointer_down(value.visible[0] + 2.0, y);
        runtime.pointer_move(value.visible[0] + value.visible[2] - 2.0, y);
        runtime.pointer_up(value.visible[0] + value.visible[2] - 2.0, y);
        runtime.frame(1.0 / 60.0);
        let selected = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-value-text-4"))
            .and_then(|element| element.selected)
            .expect("raw inspector value must stay selectable");
        assert!(!selected.is_empty());
    }

    #[test]
    fn mounted_copy_field_canonicalizes_non_tree_json() {
        fn inspector_fixture() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
            let cell = &mut inspected.cells[4];
            cell.value = Some(" { \"a\" : [ 1, 2 ], \"b\" : 2 } ".into());
            cell.rendered_value = cell.value.clone();
            cell.truncated = false;
            cell.cached_json_tree = None;
            state.inspector = Some(inspected);
            state
        }

        let mut runtime = Runtime::new(
            inspector_fixture(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        hover_click_element(&mut runtime, "row-inspector-copy-0-4");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(r#"{"a":[1,2],"b":2}"#)
        );
    }

    #[test]
    fn canonicalize_copy_value_compacts_json_and_preserves_plain_bytes() {
        assert_eq!(
            canonicalize_copy_value(" { \"a\" : [ 1, 2 ], \"b\" : 2 } "),
            r#"{"a":[1,2],"b":2}"#
        );
        assert_eq!(canonicalize_copy_value("ordinary  text"), "ordinary  text");
        assert_eq!(canonicalize_copy_value("7"), "7");
        assert_eq!(canonicalize_copy_value("NULL"), "NULL");
    }

    #[test]
    fn mounted_fallback_field_copy_canonicalizes_whitespace_json() {
        fn stale_inspector_state() -> State {
            let mut state = State::default();
            let page = TablePageRecord {
                columns: Some(vec![TableColumnRecord {
                    name: "payload".into(),
                    data_type: "TEXT".into(),
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                }]),
                column_chunks: vec![ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec![" { \"a\" : [ 1, 2 ], \"b\" : 2 } ".into()],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                }],
                offset: 0,
                page_size: 25,
                has_more: false,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: false,
                row_count: 1,
                column_count: 1,
                schema_generation: 1,
                effective_sort: None,
            };
            let prepared = grid::prepare_page_with_timestamps(
                "browse:p:d:1",
                &page,
                None,
                settings::TimestampDisplayMode::Raw,
                0,
            )
            .expect("fixture page is well formed");
            state.grid.install_page(prepared);
            state.database = Some("fixture_database".into());
            state.has_page = true;
            let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
            // A stale identity leaves no resolved cell, so the copy falls back
            // to the grid's raw value while the button stays mounted.
            inspected.row_identity = "stale-row".into();
            state.inspector = Some(inspected);
            state
        }

        let mut runtime = Runtime::new(
            stale_inspector_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-copy-0-0"))
            .expect("mounted fallback JSON copy button")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(r#"{"a":[1,2],"b":2}"#)
        );
    }

    #[test]
    fn copy_inspector_field_uses_complete_cell_while_values_are_stale() {
        fn state_with_resolved_row() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            let mut inspected = grid::inspector::inspect_row(&state.grid, 2).unwrap();
            let cell = &mut inspected.cells[4];
            cell.value = Some("{\"complete\":true}".into());
            cell.rendered_value = cell.value.clone();
            cell.truncated = false;
            cell.refresh_caches();
            state.inspector = Some(inspected);
            state
        }

        let mut state = state_with_resolved_row();
        assert!(state.grid.cell_is_truncated(2, 4));
        state.loading = true;
        assert!(!inspector_dispatch::values_current(&state));
        copy_inspector_field(&mut state, 2, 4, &mut Tx::default());
        assert!(state.error.is_none());
        assert_eq!(state.status, "Field copied");

        // A row whose identity no longer matches must not reuse the stale cell.
        let mut stale = state_with_resolved_row();
        stale.inspector.as_mut().unwrap().row_identity = "stale-row".into();
        copy_inspector_field(&mut stale, 2, 4, &mut Tx::default());
        assert_eq!(
            stale.error.as_deref(),
            Some("Copy blocked: this field is only a truncated preview")
        );
    }

    #[test]
    fn mounted_row_inspector_formats_json_and_keeps_raw_copy_and_sql_null_at_target_sizes() {
        use rune::tooling::{headless, Args};

        fn inspector_fixture() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.inspector = grid::inspector::inspect_row(&state.grid, 0);
            state.inspector_filter = TextEdit::new("payload");
            state
        }

        let artifact_dir = std::env::temp_dir().join("mydbms-rune-row-inspector");
        std::fs::create_dir_all(&artifact_dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut runtime = Runtime::new(
                inspector_fixture(),
                view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            let clipboard = rune::clipboard::memory();
            runtime.use_clipboard(&clipboard);
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("browse-grid")));
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("row-inspector-json-text-4")));
            assert!(elements.iter().any(|element| {
                element.key.as_deref() == Some("row-inspector-json-text-4")
                    && element
                        .text
                        .as_deref()
                        .is_some_and(|text| text.contains("\"source\""))
            }));
            let tree = elements
                .iter()
                .filter(|element| {
                    element
                        .key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("row-inspector") || key == "browse-grid")
                })
                .map(|element| format!("{:?} {:?} {:?}", element.key, element.text, element.rect))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(
                artifact_dir.join(format!("tree-{width}x{height}.txt")),
                tree,
            )
            .unwrap();
            runtime.frame(0.0);
            let copy_rect = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("row-inspector-copy-0-4"))
                .expect("mounted raw JSON copy button")
                .rect;
            let copy_point = (
                copy_rect[0] + copy_rect[2] / 2.0,
                copy_rect[1] + copy_rect[3] / 2.0,
            );
            runtime.pointer_move(copy_point.0, copy_point.1);
            runtime.frame(1.0 / 60.0);
            runtime.pointer_down(copy_point.0, copy_point.1);
            runtime.frame(1.0 / 60.0);
            runtime.pointer_up(copy_point.0, copy_point.1);
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
            runtime.frame(1.0 / 60.0);
            assert_eq!(
                clipboard.text().as_deref().map(String::as_str),
                Some(r#"{"source":"fixture","event":"invoice.created","sequence":1001}"#)
            );

            let png_path = artifact_dir.join(format!("row-inspector-{width}x{height}.png"));
            let spec = AppSpec::new(
                "MyDBMS Rune row inspector",
                (width as f32, height as f32),
                inspector_fixture,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                png_path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            let png = std::fs::read(png_path).expect("Rune inspector screenshot");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        }

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 2);
        let mut truncated_runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        truncated_runtime.frame(0.0);
        let truncated_elements = truncated_runtime.elements();
        assert!(truncated_elements
            .iter()
            .any(|element| element.key.as_deref() == Some("row-inspector-field-4")));
        assert!(
            truncated_elements.iter().all(|element| {
                !element
                    .key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("row-inspector-caption-"))
            }),
            "the character-count caption must not be displayed"
        );
        assert!(truncated_elements
            .iter()
            .any(|element| element.text.as_deref()
                == Some("Showing a bounded preview; copying loads the full value")));

        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 2);
        state.inspector_filter = TextEdit::new("note");
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| { element.text.as_deref() == Some("NULL") }));
        hover_click_element(&mut runtime, "row-inspector-copy-2-2");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("NULL")
        );
    }

    #[test]
    fn mounted_row_inspector_scrolls_and_keeps_the_level_across_rows() {
        fn inspector_fixture() -> State {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.inspector = grid::inspector::inspect_row(&state.grid, 0);
            let payload = &mut state.inspector.as_mut().unwrap().cells[4];
            payload.value = Some("synthetic payload line\n".repeat(200));
            payload.rendered_value = None;
            state
        }
        let mut runtime = Runtime::new(
            inspector_fixture(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        let rect = |runtime: &Runtime<State>, key: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| {
                    let keys = runtime
                        .elements()
                        .into_iter()
                        .filter_map(|element| element.key)
                        .filter(|key| key.starts_with("row-inspector"))
                        .collect::<Vec<_>>();
                    panic!("missing {key}; mounted: {keys:?}")
                })
                .rect
        };
        let settle = |runtime: &mut Runtime<State>| {
            for n in 1..12 {
                runtime.frame(n as f64 / 60.0);
            }
        };
        runtime.frame(0.0);
        let fields = rect(&runtime, "row-inspector-fields");
        let first_top = rect(&runtime, "row-inspector-field-0")[1];

        runtime.wheel(fields[0] + 4.0, fields[1] + 4.0, -100_000.0);
        settle(&mut runtime);
        assert!(
            rect(&runtime, "row-inspector-field-0")[1] < first_top - 50.0,
            "the panel must scroll under the wheel"
        );
        let last = rect(&runtime, "row-inspector-field-4");
        assert!(
            last[1] + last[3] <= fields[1] + fields[3] + 1.0,
            "the last field must be reachable: {last:?} in {fields:?}"
        );

        runtime.update(|state, _| {
            state.inspector = grid::inspector::inspect_row(&state.grid, 1);
            let payload = &mut state.inspector.as_mut().unwrap().cells[4];
            payload.value = Some("synthetic payload line\n".repeat(200));
            payload.rendered_value = None;
        });
        runtime.frame(0.5);
        assert!(
            rect(&runtime, "row-inspector-field-0")[1] < first_top - 50.0,
            "another row keeps the panel's scroll level"
        );

        runtime.wheel(fields[0] + 4.0, fields[1] + 4.0, -100_000.0);
        settle(&mut runtime);
        assert!(rect(&runtime, "row-inspector-field-0")[1] < first_top - 50.0);
        runtime.update(|state, _| state.inspector_filter = TextEdit::new("payload".to_owned()));
        runtime.frame(0.5);
        assert_eq!(
            rect(&runtime, "row-inspector-field-4")[1],
            fields[1],
            "a filter change starts at the top"
        );
    }

    #[test]
    fn mounted_row_inspector_uses_separator_rows_db_labels_and_selectable_header() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector.as_mut().unwrap().cells[3].secondary_text =
            Some("2024-01-02 03:04:05".into());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let fields = elements
            .iter()
            .filter(|element| {
                element
                    .key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("row-inspector-field-"))
            })
            .collect::<Vec<_>>();
        assert!(fields.len() > 1, "fixture must present several fields");
        for field in fields {
            assert!(
                field.fill.a < 0.01 && field.radius < 1.0,
                "field must be a flat separator row, not a raised card: {:?} fill={:?} radius={}",
                field.key,
                field.fill,
                field.radius
            );
        }
        for data_type in ["BIGINT", "DATETIME", "JSON"] {
            assert!(
                elements.iter().all(|element| {
                    // The Raw | JSON format switch legitimately reads "JSON".
                    element.path.contains("row-inspector-tree-toggle-")
                        || !element.path.contains("row-inspector-field-")
                        || element.text.as_deref() != Some(data_type)
                }),
                "column type {data_type} must not be shown on the field header"
            );
        }
        assert!(
            elements.iter().all(|element| !element
                .key
                .as_deref()
                .is_some_and(|key| key.starts_with("row-inspector-type-"))),
            "no data type chip may mount in the inspector"
        );
        assert!(
            elements
                .iter()
                .any(|element| element.text.as_deref() == Some("DB")),
            "the DB label must be present on rewritten timestamps"
        );
        let secondary = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-db-3"))
            .expect("secondary timestamp stays as a muted caption");
        assert_eq!(secondary.text.as_deref(), Some("2024-01-02 03:04:05"));
        let name = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-column-name-0"))
            .expect("selectable column name");
        let rect = name.rect;
        let y = rect[1] + rect[3] / 2.0;
        runtime.pointer_down(rect[0] + 1.0, y);
        runtime.pointer_move(rect[0] + rect[2] - 1.0, y);
        runtime.pointer_up(rect[0] + rect[2] - 1.0, y);
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.elements().iter().any(|element| {
                element.key.as_deref() == Some("row-inspector-column-name-0")
                    && element.selected.is_some()
            }),
            "the column name must be selectable text"
        );
    }

    #[test]
    fn mounted_row_inspector_cards_put_actions_on_the_header_and_value_below() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut inspected = grid::inspector::inspect_row(&state.grid, 0).unwrap();
        let cell = &mut inspected.cells[4];
        cell.value = Some("plain   text".into());
        cell.rendered_value = cell.value.clone();
        cell.refresh_caches();
        state.inspector = Some(inspected);
        state.inspector_filter = TextEdit::new("payload");
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect
        };
        let name = rect("row-inspector-column-name-4");
        let add = rect("row-inspector-capture-0-4");
        let copy = rect("row-inspector-copy-0-4");
        let value = rect("row-inspector-value-4");
        let field = rect("row-inspector-field-4");

        for action in [add, copy] {
            assert!(
                action[1] <= name[1] + name[3] && action[1] + action[3] >= name[1],
                "header actions must share the column-name line: name={name:?} action={action:?}"
            );
            assert!(
                action[1] < value[1],
                "actions must not be orphaned below the value: value={value:?}"
            );
        }
        assert!(
            value[2] >= field[2] - 30.0,
            "value must be full width below the name, not a 124px name column: \
             field={field:?} value={value:?}"
        );
        assert!(name[3] <= 48.0, "column name wrapped: {name:?}");
        assert!(value[3] <= 24.0, "value wrapped across lines: {value:?}");
    }

    #[test]
    fn mounted_row_inspector_formatted_json_is_bounded() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector_filter = TextEdit::new("payload");
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let json_view = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("row-inspector-json-view-4"))
            .expect("mounted formatted JSON view")
            .rect;
        assert!(
            json_view[3] > 0.0 && json_view[3] <= 280.0,
            "formatted JSON must stay inside its bounded viewport: {json_view:?}"
        );
    }

    #[test]
    fn mounted_twenty_column_inspector_is_two_tab_stops_with_roving_field_keys() {
        fn twenty_column_state() -> State {
            let mut state = State::default();
            let columns: Vec<TableColumnRecord> = (0..20)
                .map(|index| TableColumnRecord {
                    name: format!("column_{index:02}"),
                    data_type: if index == 4 {
                        "JSON".into()
                    } else {
                        "TEXT".into()
                    },
                    nullable: false,
                    column_key: String::new(),
                    is_auto_increment: false,
                })
                .collect();
            let chunks: Vec<ColumnChunk> = (0..20)
                .map(|index| ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: Vec::new(),
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: vec![if index == 4 {
                        r#"{"b":2,"a":1}"#.into()
                    } else {
                        format!("value {index}")
                    }],
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                })
                .collect();
            let page = TablePageRecord {
                columns: Some(columns),
                column_chunks: chunks,
                offset: 0,
                page_size: 25,
                has_more: false,
                connection_acquire_ms: 0,
                metadata_ms: 0,
                query_decode_ms: 0,
                pool_reused: false,
                row_count: 1,
                column_count: 20,
                schema_generation: 1,
                effective_sort: None,
            };
            let prepared = grid::prepare_page_with_timestamps(
                "browse:p:d:t",
                &page,
                None,
                settings::TimestampDisplayMode::Raw,
                0,
            )
            .expect("twenty-column fixture page");
            state.grid.install_page(prepared);
            state.database = Some("d".into());
            state.has_page = true;
            state.inspector = grid::inspector::inspect_row(&state.grid, 0);
            state
        }

        fn inspector_only(state: &State, _: &mut Cx<State>) -> El {
            row_inspector(
                state,
                state.inspector.as_ref().unwrap(),
                &rune_theme_opencode::kit(true),
            )
        }

        fn focused_key(runtime: &Runtime<State>) -> Option<String> {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .and_then(|element| element.key)
        }

        let mut runtime = Runtime::new(
            twenty_column_state(),
            inspector_only,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.on_key = Some(copy_shortcut);
        // The stock macOS keyboard setting: buttons are not Tab stops, fields and
        // lists are. With Full Keyboard Access every button becomes one, as usual.
        runtime.set_full_keyboard_access(false);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        // Tab cycles filter -> the fields group -> filter: two stops, not 40-60.
        let mut stops = Vec::new();
        for _ in 0..6 {
            runtime.key(KeyEvent {
                key: Key::Tab,
                mods: Default::default(),
            });
            runtime.frame(1.0 / 60.0);
            let focused = focused_key(&runtime).expect("Tab leaves focus somewhere");
            if stops.contains(&focused) {
                break;
            }
            stops.push(focused);
        }
        assert_eq!(
            stops,
            ["input".to_string(), "row-inspector-field-0".to_string()],
            "the filter and the fields group are the panel's two Tab stops"
        );

        let press = |runtime: &mut Runtime<State>, key: Key| {
            runtime.key(KeyEvent {
                key,
                mods: Default::default(),
            });
            runtime.frame(1.0 / 60.0);
        };

        // The cycle above ended back on the filter; enter the fields group.
        press(&mut runtime, Key::Tab);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-0")
        );
        press(&mut runtime, Key::Down);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-1")
        );
        press(&mut runtime, Key::End);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-19")
        );
        press(&mut runtime, Key::Home);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-0")
        );
        press(&mut runtime, Key::PageDown);
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-10")
        );
        press(&mut runtime, Key::Home);
        for _ in 0..4 {
            press(&mut runtime, Key::Down);
        }
        assert_eq!(
            focused_key(&runtime).as_deref(),
            Some("row-inspector-field-4")
        );

        // Space expands the JSON, Enter copies it, Cmd-C copies a plain field.
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("row-inspector-json-text-4")));
        press(&mut runtime, Key::Text(" ".into()));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("row-inspector-value-4")));
        press(&mut runtime, Key::Enter);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(r#"{"b":2,"a":1}"#),
            "Enter copies the canonical JSON"
        );

        press(&mut runtime, Key::Down);
        runtime.key(KeyEvent {
            key: Key::Command('c'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("value 5")
        );

        runtime.key(KeyEvent {
            key: Key::Command('i'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.elements().iter().any(|element| {
                element.focused && element.path.contains("row-inspector-filter")
            }),
            "Shift-Cmd-I jumps to the filter"
        );
    }

    #[test]
    fn inspector_json_raw_toggle_switches_presentation_and_is_row_scoped() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let modes = |rt: &Runtime<State>| {
            let field = "row-inspector-field-4".to_owned();
            let mut segments = rt
                .elements()
                .into_iter()
                .filter(|e| {
                    !e.exiting
                        && e.path.contains(&field)
                        && matches!(e.key.as_deref(), Some("segment0") | Some("segment1"))
                })
                .map(|e| (e.key.unwrap_or_default(), e.label.unwrap_or_default()))
                .collect::<Vec<_>>();
            segments.sort();
            segments
                .into_iter()
                .map(|(_, label)| label)
                .collect::<Vec<_>>()
        };
        let pick = |rt: &mut Runtime<State>, label: &str| {
            let field = "row-inspector-field-4".to_owned();
            let rect = rt
                .elements()
                .into_iter()
                .find(|e| {
                    e.role == "radio"
                        && e.label.as_deref() == Some(label)
                        && e.path.contains(&field)
                })
                .unwrap_or_else(|| panic!("missing {label} segment in {field}"))
                .rect;
            let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
            rt.pointer_down(point.0, point.1);
            rt.pointer_up(point.0, point.1);
            rt.frame(1.0 / 60.0);
        };
        assert_eq!(modes(&rt), ["Raw", "JSON"]);
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-inspector-json-text-4")));

        pick(&mut rt, "Raw");
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-inspector-value-4")));

        pick(&mut rt, "JSON");
        assert!(rt
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-inspector-json-text-4")));

        pick(&mut rt, "Raw");
        click_element(&mut rt, "row-inspector-footer-walk-next");
        assert_eq!(
            modes(&rt),
            ["Raw", "JSON"],
            "a different row starts with the JSON view selected again"
        );
    }

    #[test]
    fn browse_inspector_and_modal_keep_grid_mounted_and_escape_dismisses() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_inspector_scene(&mut state);
            let mut runtime = Runtime::new(state, view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {size:?}"))
                    .rect
            };
            let grid = rect("browse-grid-hscroll");
            let panel = rect("row-inspector");
            let footer = rect("browse-status-footer");
            assert!(
                grid[2] > 150.0,
                "grid lost its browse area at {size:?}: {grid:?}"
            );
            assert!(panel[2] >= 280.0 && panel[2] <= 520.0);
            assert!(grid[0] + grid[2] <= panel[0] + 1.0);
            assert!(footer[1] + footer[3] <= size.1 + 1.0);
        }

        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);
        click_element(&mut runtime, "row-inspector-footer-walk-next");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 3);
        click_element(&mut runtime, "row-inspector-footer-walk-previous");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);

        // The footer walk stops at both ends instead of wrapping.
        for _ in 0..2 {
            click_element(&mut runtime, "row-inspector-footer-walk-previous");
        }
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 0);
        click_element(&mut runtime, "row-inspector-footer-walk-previous");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 0);
        let last = runtime.state.grid.row_count() - 1;
        for _ in 0..=last {
            click_element(&mut runtime, "row-inspector-footer-walk-next");
        }
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, last);
        click_element(&mut runtime, "row-inspector-footer-walk-next");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, last);

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        cell_host::open(&mut state, 1, 1);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("cell-editor-modal-content")));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid")));
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.cell_editor.is_none());
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid")));
    }

    #[test]
    fn double_press_on_non_first_grid_column_opens_exact_cell_and_escape_restores_selection() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let event_column = state.grid.column_identity_at(1).unwrap().to_owned();
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);

        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&event_column))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("first row's non-first column cell is rendered");
        let (x, y) = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);

        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        assert!(runtime.state.cell_editor.is_none());
        assert_eq!(runtime.state.grid.selected_row_indices(), [0]);

        for _ in 0..12 {
            runtime.frame(1.0 / 120.0);
        }
        // The pointer remains stationary while the selected-row inspector
        // narrows the grid. Keep the second press at the user's original hit
        // location; synthesizing a new move would change the actual target.
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);

        let editor = runtime
            .state
            .cell_editor
            .as_ref()
            .expect("double-press opens the cell editor");
        let target = editor
            .target
            .as_ref()
            .expect("fixture row has a primary key");
        assert_eq!(target.target_column, "event");
        assert_eq!(runtime.state.grid.selected_row_indices(), [0]);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid")));

        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.cell_editor.is_none());
        assert_eq!(runtime.state.grid.selected_row_indices(), [0]);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid")));
    }

    #[test]
    fn startup_profile_click_and_arrow_keys_preserve_swift_activation_contract() {
        let mut rt = Runtime::new(
            connections::fixture_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        click_element(&mut rt, "connection-profile-fixture-profile-01");
        assert_eq!(rt.state.profile.as_deref(), Some("fixture-profile-01"));
        rt.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        rt.frame(0.1);
        assert_eq!(rt.state.profile.as_deref(), Some("fixture-profile-01"));
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        rt.frame(0.2);
        assert_eq!(rt.state.profile.as_deref(), Some("fixture-profile-02"));
    }

    #[test]
    fn mounted_grid_option_arrows_switch_tables_and_cmd_p_scopes_the_palette() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables = vec!["customers".into(), "fixture_events".into(), "orders".into()];
        // A live engine keeps the browse surface mounted while the next page
        // loads, as it does in the product; the worker itself never completes
        // here because the test has no app handle to deliver into.
        state.engine = Some(isolated_test_engine("grid-table-switch"));
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.set_system_reduced_motion(true);
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        click_element(&mut runtime, "browse-grid");
        let option_arrow = |runtime: &mut Runtime<State>, key: Key| {
            runtime.key(KeyEvent {
                key,
                mods: rune::Mods {
                    alt: true,
                    ..Default::default()
                },
            });
            for _ in 0..5 {
                runtime.frame(1.0 / 60.0);
            }
        };
        // The engine would deliver the next page and remount the grid; this
        // fixture has no app handle to deliver into, so restore the page mount
        // that focus returns to after a real load.
        let remount_page = |runtime: &mut Runtime<State>| {
            runtime.state.has_page = true;
            runtime.invalidate();
            for _ in 0..5 {
                runtime.frame(1.0 / 60.0);
            }
        };
        option_arrow(&mut runtime, Key::Down);
        assert_eq!(runtime.state.table.as_deref(), Some("orders"));
        remount_page(&mut runtime);
        option_arrow(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.table.as_deref(),
            Some("orders"),
            "the last table clamps"
        );
        remount_page(&mut runtime);
        option_arrow(&mut runtime, Key::Up);
        assert_eq!(runtime.state.table.as_deref(), Some("fixture_events"));
        remount_page(&mut runtime);
        option_arrow(&mut runtime, Key::Up);
        assert_eq!(runtime.state.table.as_deref(), Some("customers"));
        remount_page(&mut runtime);
        option_arrow(&mut runtime, Key::Up);
        assert_eq!(
            runtime.state.table.as_deref(),
            Some("customers"),
            "the first table clamps"
        );

        runtime.key(KeyEvent {
            key: Key::Command('p'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.palette_open);
        assert_eq!(
            runtime.state.palette_layer,
            command_palette::Layer::Tables {
                database: command_palette::Database {
                    profile_id: "fixture-profile".into(),
                    name: "fixture_database".into(),
                }
            },
            "Cmd-P opens the palette already scoped to this database's tables"
        );
        assert!(runtime
            .state
            .palette_results
            .items
            .iter()
            .any(|item| item.title == "orders"));
    }

    #[test]
    fn startup_cards_open_on_one_click_and_add_opens_real_editor() {
        let mut rt = Runtime::new(
            connections::fixture_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        click_element(&mut rt, "quick-connect-card-0");
        // The synthetic scene has no engine: activation reaches the host and
        // reports its safe error rather than silently doing nothing.
        assert!(rt.state.quick_connect_error.is_some());
        click_element(&mut rt, "connection-add");
        assert!(rt.state.profile_editor.is_some());
    }

    #[test]
    fn startup_card_grid_has_uniform_columns_and_clear_window_controls() {
        for size in [(1280.0, 800.0), (900.0, 620.0)] {
            let mut rt = Runtime::new(
                connections::fixture_state(),
                view,
                size,
                Env::new(true, 1.0),
            );
            for frame in 0..3 {
                rt.frame(frame as f64 / 60.0);
            }
            let elements = rt.elements();
            let cards = elements
                .iter()
                .filter(|e| {
                    e.key.as_deref().is_some_and(|k| {
                        k.strip_prefix("quick-connect-card-")
                            .is_some_and(|index| index.parse::<usize>().is_ok())
                    })
                })
                .collect::<Vec<_>>();
            let width = cards[0].rect[2];
            for card in cards {
                assert!((card.rect[2] - width).abs() < 1.0);
                assert!(card.rect[0] >= 260.0);
                assert!(card.rect[0] + card.rect[2] <= size.0 + 1.0);
            }
            let add = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("connection-add"))
                .unwrap();
            assert!(add.rect[1] >= 36.0);
        }
    }

    #[test]
    fn selected_connection_toolbar_fits_narrow_window() {
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-01".into());
        state.databases = vec!["example_tenant".into()];
        let mut rt = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        for frame in 0..3 {
            rt.frame(frame as f64 / 60.0);
        }
        let elements = rt.elements();
        for key in ["database-select-trigger", "route-browse", "route-sql"] {
            let e = elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap();
            assert!(e.rect[0] >= 260.0, "{key} overlaps sidebar");
            assert!(e.rect[0] + e.rect[2] <= 901.0, "{key} outside window");
        }
    }

    #[test]
    fn database_selection_keeps_shared_shell_and_table_list() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.table = None;
        state.has_page = false;
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        for key in [
            "context-tab-strip",
            "start-context-toolbar",
            "table-search",
            "route-browse",
            "route-sql",
        ] {
            assert!(
                elements.iter().any(|e| e.key.as_deref() == Some(key)),
                "missing {key}"
            );
        }
        assert!(!elements
            .iter()
            .any(|e| e.key.as_deref() == Some("app-toolbar")));
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("saved-tab-strip")),
            "the old duplicate tab row must not reserve space"
        );
    }

    #[test]
    fn cell_editor_modal_is_resizable_by_its_corner_handle() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        cell_host::open(&mut state, 0, 1);
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let rect = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-resize-handle"))
            .expect("resize handle is mounted")
            .rect;
        let modal = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-modal-content"))
            .expect("modal is mounted")
            .rect;
        assert!((modal[2] - 700.0).abs() <= 1.0, "{modal:?}");
        assert!((modal[3] - 500.0).abs() <= 1.0, "{modal:?}");
        assert!(
            (rect[0] + rect[2] - (modal[0] + modal[2])).abs() <= 2.0
                && (rect[1] + rect[3] - (modal[1] + modal[3])).abs() <= 2.0,
            "handle must sit on the modal's bottom-right corner: {rect:?} vs {modal:?}"
        );

        let start_x = rect[0] + rect[2] / 2.0;
        let start_y = rect[1] + rect[3] / 2.0;
        rt.pointer_move(start_x, start_y);
        rt.pointer_down(start_x, start_y);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(start_x + 120.0, start_y + 60.0);
        rt.frame(2.0 / 60.0);
        rt.pointer_up(start_x + 120.0, start_y + 60.0);
        rt.frame(3.0 / 60.0);

        assert_eq!(rt.state.cell_editor_width, 820.0);
        assert_eq!(rt.state.cell_editor_height, 560.0);
        let resized = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-modal-content"))
            .expect("modal is still mounted")
            .rect;
        assert!((resized[2] - 820.0).abs() <= 1.0, "{resized:?}");
        assert!((resized[3] - 560.0).abs() <= 1.0, "{resized:?}");

        rt.state.cell_editor_width = 5000.0;
        rt.state.cell_editor_height = 5000.0;
        rt.invalidate();
        for step in 4..=63 {
            rt.frame(step as f64 / 60.0);
        }
        let clamped = rt
            .elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("cell-editor-modal-content"))
            .expect("modal is still mounted")
            .rect;
        assert!((clamped[2] - 860.0).abs() <= 1.0, "{clamped:?}");
        assert!((clamped[3] - 580.0).abs() <= 1.0, "{clamped:?}");
    }

    #[test]
    fn cell_editor_mounts_and_navigation_discards_draft() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        cell_host::open(&mut state, 0, 1);
        assert!(state.cell_editor.is_some());
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        return_to_connections(&mut rt.state);
        assert!(rt.state.cell_editor.is_none());
    }

    fn no_primary_key_page(value: &str) -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "value".into(),
                data_type: "VARCHAR(32)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![value.into()],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    fn primary_key_page(ids: &[i64]) -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::SignedInteger,
                null_bitmap: Vec::new(),
                int64_values: ids.to_vec(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: ids.len() as u32,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    fn diff_page_for_context(context: &str, events: &[(i64, &str)]) -> snapshot_diff::DiffPage {
        let columns = vec![
            TableColumnRecord {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "event".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ];
        let request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        };
        let bitmap_len = events.len().div_ceil(8);
        let page = TablePageRecord {
            columns: Some(columns.clone()),
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::SignedInteger,
                    null_bitmap: vec![0; bitmap_len],
                    int64_values: events.iter().map(|(id, _)| *id).collect(),
                    float64_values: Vec::new(),
                    string_values: Vec::new(),
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                },
                ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: vec![0; bitmap_len],
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: events.iter().map(|(_, event)| (*event).into()).collect(),
                    binary_values: Vec::new(),
                    truncated_bitmap: vec![0; bitmap_len],
                },
            ],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: events.len() as u32,
            column_count: 2,
            schema_generation: 1,
            effective_sort: None,
        };
        snapshot_diff::DiffPage::from_record(context, request, vec![], &columns, &page)
            .expect("valid typed test page")
    }

    fn cached_schema_page(events: &[(i64, &str)]) -> TablePageRecord {
        let bitmap_len = events.len().div_ceil(8);
        TablePageRecord {
            columns: None,
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::SignedInteger,
                    null_bitmap: vec![0; bitmap_len],
                    int64_values: events.iter().map(|(id, _)| *id).collect(),
                    float64_values: Vec::new(),
                    string_values: Vec::new(),
                    binary_values: Vec::new(),
                    truncated_bitmap: Vec::new(),
                },
                ColumnChunk {
                    kind: ColumnKind::Text,
                    null_bitmap: vec![0; bitmap_len],
                    int64_values: Vec::new(),
                    float64_values: Vec::new(),
                    string_values: events.iter().map(|(_, event)| (*event).into()).collect(),
                    binary_values: Vec::new(),
                    // The FFI omits all trailing zero truncation bits.
                    truncated_bitmap: Vec::new(),
                },
            ],
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: events.len() as u32,
            column_count: 2,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    fn diff_columns() -> Vec<TableColumnRecord> {
        vec![
            TableColumnRecord {
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                column_key: "PRI".into(),
                is_auto_increment: false,
            },
            TableColumnRecord {
                name: "event".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            },
        ]
    }

    fn diff_browse_request() -> TableBrowseInput {
        TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            sort: None,
            filters: Vec::new(),
            default_sort: None,
        }
    }

    #[test]
    fn repro_real_refresh_path_installs_diff_against_retained_page() {
        let context = "tab/profile/database/table";
        let key = grid_table_key("profile", "database", "table");
        let mut state = State::default();

        let before_record =
            cached_schema_page(&[(1001, "invoice.created"), (1002, "payment.authorized")]);
        let before_grid = grid::prepare_page_with_timestamps(
            key.clone(),
            &before_record,
            Some(&diff_columns()),
            settings::TimestampDisplayMode::Raw,
            0,
        )
        .unwrap();
        state.grid.install_page(before_grid);
        state.grid_key = Some(key.clone());
        let before = snapshot_diff::DiffPage::from_record(
            context,
            diff_browse_request(),
            vec![],
            &diff_columns(),
            &before_record,
        )
        .unwrap();
        install_browse_diff_prepared(&mut state, context.into(), Arc::new(before), None, None);
        assert!(state.grid.diff().is_none());

        clear_browse_diff(&mut state, context);
        let baseline = state.browse_presentation.comparison_baseline(context);
        assert!(baseline.is_some(), "baseline must survive controls_changed");
        let cached = state.grid.column_metadata();
        let after_record = cached_schema_page(&[
            (1001, "payment.authorized"),
            (1002, "payment.authorized"),
            (1013, "payment.captured"),
        ]);
        let after = snapshot_diff::DiffPage::from_record(
            context,
            diff_browse_request(),
            vec![],
            &cached,
            &after_record,
        )
        .expect("cached-schema refresh page must decode");
        let visible = baseline
            .as_deref()
            .and_then(|previous| snapshot_diff::diff(previous, &after))
            .map(Arc::new);
        assert!(visible.is_some(), "refresh must compute a diff");

        let prepared = grid::prepare_page_with_timestamps(
            key.clone(),
            &after_record,
            Some(&cached),
            settings::TimestampDisplayMode::Raw,
            0,
        )
        .unwrap();
        install_grid_page(&mut state.grid, &key, true, prepared, true);
        install_browse_diff_prepared(
            &mut state,
            context.into(),
            Arc::new(after),
            baseline,
            visible,
        );
        let installed = state.grid.diff().expect("refresh must install the diff");
        assert_eq!(installed.added_rows, vec![2]);
        assert_eq!(
            installed.changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );
    }

    #[test]
    fn filter_apply_replaces_baseline_before_the_next_identical_refresh() {
        let context = "tab/profile/database/table";
        let mut state = State::default();
        let mut request = diff_browse_request();
        let read_page = |request, events: &[(i64, &str)]| {
            snapshot_diff::DiffPage::from_record(
                context,
                request,
                vec![],
                &diff_columns(),
                &cached_schema_page(events),
            )
            .unwrap()
        };
        let before = read_page(request.clone(), &[(1, "old")]);
        install_browse_diff_prepared(&mut state, context.into(), Arc::new(before), None, None);

        request.filters.push(my_dbms_ffi::TableFilterInput {
            column: "event".into(),
            operator: my_dbms_ffi::TableFilterOperator::Contains,
            value: Some("new".into()),
            second_value: None,
        });
        let baseline = state.browse_presentation.comparison_baseline(context);
        let filtered = read_page(request.clone(), &[(2, "new")]);
        let (page, compared_to, visible) = prepare_browse_diff(filtered, baseline, true);
        install_browse_diff_prepared(&mut state, context.into(), page, compared_to, visible);
        assert!(state.grid.diff().is_none());

        let baseline = state.browse_presentation.comparison_baseline(context);
        let refreshed = read_page(request, &[(2, "new value"), (3, "new row")]);
        assert!(
            prepare_browse_diff(refreshed.clone(), baseline.clone(), false)
                .2
                .is_none()
        );
        let (page, compared_to, visible) = prepare_browse_diff(refreshed, baseline, true);
        install_browse_diff_prepared(&mut state, context.into(), page, compared_to, visible);
        let diff = state
            .grid
            .diff()
            .expect("same-filter refresh highlights changes");
        assert_eq!(diff.added_rows, vec![1]);
        assert_eq!(
            diff.changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );
    }

    #[test]
    fn newer_request_generation_supersedes_older_same_target_result() {
        let mut generation = 0;
        let first_request = next_generation(&mut generation);
        let second_request = next_generation(&mut generation);

        assert!(!generation_is_current(generation, first_request));
        assert!(generation_is_current(generation, second_request));
    }

    #[test]
    fn page_completion_from_previous_profile_is_rejected() {
        let mut state = State {
            profile: Some("profile-a".into()),
            database: Some("database-a".into()),
            table: Some("events".into()),
            page_generation: 12,
            ..State::default()
        };
        tabs_host::initialize(&mut state, None);
        assert!(page_completion_is_current(
            &state,
            "profile-a",
            "database-a",
            "events",
            "rune-tab-1",
            "rune-tab-session-1",
            12
        ));

        state.profile = Some("profile-b".into());
        next_generation(&mut state.page_generation);
        assert!(!page_completion_is_current(
            &state,
            "profile-a",
            "database-a",
            "events",
            "rune-tab-1",
            "rune-tab-session-1",
            12
        ));
    }

    #[test]
    fn superseded_delete_refresh_does_not_leak_status_to_a_later_page() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 2;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };

        let stale =
            grid::prepare_page("browse:stale", &no_primary_key_page("stale"), None).unwrap();
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: tab_id.clone(),
                session_id: session_id.clone(),
                generation: 1,
                key: key.clone(),
                presentation_key: presentation_key.clone(),
                displayed_request: displayed_request.clone(),
                result: Ok((stale, false, false, 1, 0, None, None)),
                timestamp_handle: handle.clone(),
                refresh_status: Some("Deleted 2 rows.".into()),
            },
        );
        assert_ne!(state.status, "Deleted 2 rows.");

        let current =
            grid::prepare_page("browse:current", &no_primary_key_page("current"), None).unwrap();
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 2,
                key,
                presentation_key,
                displayed_request,
                result: Ok((current, false, false, 1, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert_eq!(state.status, "Rows 1–1 loaded");
    }

    #[test]
    fn complete_table_page_installs_an_empty_page_with_sane_paging_state() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 2;
        state.browse.offset = 25;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        let empty = grid::prepare_page(key.clone(), &primary_key_page(&[]), None).unwrap();

        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 2,
                key,
                presentation_key,
                displayed_request,
                result: Ok((empty, false, true, 0, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );

        assert!(state.has_page);
        assert_eq!(state.grid.row_count(), 0);
        assert_eq!(state.browse.offset, 0);
        assert!(!state.grid_has_more);
        assert_eq!(state.status, "No rows on this page");
        assert!(state.error.is_none());
        assert!(!state.loading);
    }

    #[test]
    fn complete_table_page_records_retained_error_only_when_a_page_is_installed() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 2;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };

        state.has_page = true;
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: tab_id.clone(),
                session_id: session_id.clone(),
                generation: 2,
                key: key.clone(),
                presentation_key: presentation_key.clone(),
                displayed_request: displayed_request.clone(),
                result: Err("page refresh failed".into()),
                timestamp_handle: handle.clone(),
                refresh_status: None,
            },
        );
        assert_eq!(
            state.retained_data_error.as_deref(),
            Some("page refresh failed")
        );
        assert_eq!(state.error.as_deref(), Some("page refresh failed"));
        assert_eq!(state.status, "Browse failed");

        state.has_page = false;
        state.retained_data_error = None;
        state.error = None;
        state.page_generation = 3;
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 3,
                key,
                presentation_key,
                displayed_request,
                result: Err("page load failed".into()),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert!(
            state.retained_data_error.is_none(),
            "a load failure with no installed page belongs only to the failed pane"
        );
        assert_eq!(state.error.as_deref(), Some("page load failed"));
    }

    #[test]
    fn stale_auto_refresh_completion_clears_pending_flag() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 7;
        state.auto_refresh_pending = Some(7);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        let stale =
            grid::prepare_page("browse:auto-refresh", &no_primary_key_page("stale"), None).unwrap();

        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: "a-different-tab".into(),
                session_id: "a-different-session".into(),
                generation: 7,
                key,
                presentation_key,
                displayed_request,
                result: Ok((stale, false, false, 1, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );

        assert_eq!(state.auto_refresh_pending, None);
        assert!(
            state.toasts.records.is_empty(),
            "a fenced auto-refresh completion must not raise a toast"
        );
    }

    #[test]
    fn auto_refresh_failure_toasts_only_for_its_own_generation() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 8;
        state.auto_refresh_pending = Some(7);
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };

        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: tab_id.clone(),
                session_id: session_id.clone(),
                generation: 8,
                key: key.clone(),
                presentation_key: presentation_key.clone(),
                displayed_request: displayed_request.clone(),
                result: Err("an unrelated page failed".into()),
                timestamp_handle: handle.clone(),
                refresh_status: None,
            },
        );
        assert_eq!(state.auto_refresh_pending, Some(7));
        assert!(
            state.toasts.records.is_empty(),
            "a later unrelated failure must not inherit the auto-refresh toast"
        );

        state.page_generation = 7;
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 7,
                key,
                presentation_key,
                displayed_request,
                result: Err("auto refresh failed".into()),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert_eq!(state.auto_refresh_pending, None);
        assert_eq!(state.toasts.records.len(), 1);
        assert_eq!(state.toasts.records[0].title, "Refresh failed");
    }

    #[test]
    fn auto_refresh_failure_keeps_the_retained_page_status() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.status = "Fixture · synthetic rows only".into();
        state.retained_page_status = Some("Fixture · synthetic rows only".into());
        state.page_generation = 11;
        state.auto_refresh_pending = Some(11);
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: tab_id.clone(),
                session_id: session_id.clone(),
                generation: 11,
                key: key.clone(),
                presentation_key: presentation_key.clone(),
                displayed_request: displayed_request.clone(),
                result: Err("auto refresh failed".into()),
                timestamp_handle: handle.clone(),
                refresh_status: None,
            },
        );
        assert_ne!(state.status, "Browse failed");
        assert_eq!(state.status, "Fixture · synthetic rows only");
        assert_eq!(
            state.retained_data_error.as_deref(),
            Some("auto refresh failed")
        );
        assert_eq!(state.toasts.records[0].title, "Refresh failed");

        state.retained_page_status = None;
        state.page_generation = 12;
        state.auto_refresh_pending = Some(12);
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 12,
                key,
                presentation_key,
                displayed_request,
                result: Err("auto refresh failed again".into()),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert_ne!(state.status, "Browse failed");
        assert_eq!(state.status, "Refresh failed; showing last loaded page");
    }

    #[test]
    fn auto_refresh_page_completion_keeps_the_inspector_open() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector_filter = TextEdit::new("payload");
        state.page_generation = 2;
        state.auto_refresh_pending = Some(2);
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        let refreshed = grid::prepare_page(
            "browse:auto-refresh",
            &no_primary_key_page("refreshed"),
            None,
        )
        .unwrap();
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id: tab_id.clone(),
                session_id: session_id.clone(),
                generation: 2,
                key: key.clone(),
                presentation_key: presentation_key.clone(),
                displayed_request: displayed_request.clone(),
                result: Ok((refreshed, false, false, 1, 0, None, None)),
                timestamp_handle: handle.clone(),
                refresh_status: None,
            },
        );
        assert!(
            state.inspector.is_some(),
            "an auto-refresh must not close the inspector mid arrow-walk"
        );
        assert_eq!(state.inspector_filter.text, "payload");

        let explicit =
            grid::prepare_page("browse:explicit", &no_primary_key_page("explicit"), None).unwrap();
        state.page_generation = 3;
        state.auto_refresh_pending = None;
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 3,
                key,
                presentation_key,
                displayed_request,
                result: Ok((explicit, false, false, 1, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert!(state.inspector.is_none());
        assert!(state.inspector_filter.text.is_empty());
    }

    #[test]
    fn complete_table_page_clears_stale_inspector_and_column_filter() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector_filter = TextEdit::new("payload");
        state.page_generation = 2;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        let refreshed =
            grid::prepare_page("browse:refreshed", &no_primary_key_page("refreshed"), None)
                .unwrap();
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 2,
                key,
                presentation_key,
                displayed_request,
                result: Ok((refreshed, false, false, 1, 0, None, None)),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert!(state.inspector.is_none());
        assert!(state.inspector_filter.text.is_empty());
    }

    #[test]
    fn choose_table_clears_stale_inspector_and_column_filter() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector_filter = TextEdit::new("payload");
        assert!(state.inspector.is_some());

        choose_table(&mut state, "another_table".into(), false);

        assert!(state.inspector.is_none());
        assert!(state.inspector_filter.text.is_empty());
    }

    #[test]
    fn closing_row_inspector_clears_stale_column_filter() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.inspector_filter = TextEdit::new("payload");
        assert!(state.inspector.is_some());

        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        click_labeled_in(&mut runtime, "Close", "row-inspector");

        assert!(runtime.state.inspector.is_none());
        assert!(runtime.state.inspector_filter.text.is_empty());
    }

    #[test]
    fn tab_switch_clears_stale_inspector_and_column_filter() {
        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        state.inspector_filter = TextEdit::new("payload");
        assert!(state.inspector.is_some());

        tabs_host::restore_active(&mut state, false);

        assert!(state.inspector.is_none());
        assert!(state.inspector_filter.text.is_empty());
    }

    #[test]
    fn engine_unavailable_page_request_clears_pending_refresh_status() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        assert!(state.engine.is_none());
        state.pending_refresh_status = Some("Deleted 2 rows.".into());
        request_table_page(&mut state, true, None);
        assert!(state.pending_refresh_status.is_none());
        assert_eq!(state.status, "Engine unavailable");
    }

    #[test]
    fn route_switches_preserve_editor_and_keep_sql_rows_separate_from_browse() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let browse_rows = state.grid.row_count();
        fixture_sql_scene(&mut state);
        assert_eq!(state.grid.row_count(), browse_rows);
        assert_eq!(state.query_grid.row_count(), 1);
        assert!(state.query_model.editor.text.starts_with("SELECT id"));
        state.route = Route::Browse;
        assert_eq!(state.grid.row_count(), browse_rows);
        assert_eq!(
            state.query_model.editor.text,
            "SELECT id, email FROM customers WHERE id = 42;"
        );
    }

    #[test]
    fn query_result_exactly_at_limit_does_not_infer_more_rows() {
        let mut state = State::default();
        state.route = Route::Sql;
        state.query_model.row_limit = 1;
        state.query_model.has_more = false; // carried from TablePageRecord.has_more
        state.query_prepared =
            grid::prepare_page("query:test", &no_primary_key_page("one"), None).ok();
        state.install_query_page(no_primary_key_page("one"));
        assert_eq!(state.query_model.result_rows, 1);
        assert!(!state.query_model.has_more);
    }

    #[test]
    fn context_change_invalidates_query_generation_and_cancels_token() {
        let mut state = State::default();
        state.profiles.push(ConnectionProfileRecord {
            id: "profile-a".into(),
            name: "Synthetic A".into(),
            host: "a.invalid".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        });
        state.profile = Some("profile-a".into());
        state.database = Some("tenant-a".into());
        let request = match state.query_model.controller.prepare(
            &query::QueryContext {
                profile_id: "profile-a".into(),
                database: "tenant-a".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            },
            "SELECT 1",
            0,
            query::StatementSelection::All,
            10,
        ) {
            query::PrepareQuery::Dispatch(r) => r,
            _ => unreachable!(),
        };
        state.query_model.active_token = Some(request.token.clone());
        let generation = state.query_generation;
        choose_database(&mut state, "tenant-b".into());
        assert!(request.token.is_cancelled());
        assert!(state.query_generation != generation);
        assert!(!state.query_model.controller.accept_result(
            request.generation,
            Err(my_dbms_ffi::ExplorerError::Explorer)
        ));
    }

    #[test]
    fn query_dispatch_records_profile_engine_for_error_copy() {
        fn dispatched_connection_error(engine: ProfileEngine) -> String {
            let mut state = State::default();
            state.profiles.push(ConnectionProfileRecord {
                id: "wired-profile".into(),
                name: "Synthetic".into(),
                host: String::new(),
                port: 0,
                username: String::new(),
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine,
                d1_account_id: None,
            });
            state.profile = Some("wired-profile".into());
            state.database = Some("tenant".into());

            let request = match state.query_model.controller.prepare(
                &query::QueryContext {
                    profile_id: "wired-profile".into(),
                    database: "tenant".into(),
                    access_mode: ProfileAccessMode::ReadOnly,
                },
                "SELECT 1",
                0,
                query::StatementSelection::All,
                10,
            ) {
                query::PrepareQuery::Dispatch(request) => request,
                _ => unreachable!(),
            };
            state.query_model.active_token = Some(request.token.clone());
            // No engine is installed, so dispatch only records the profile's
            // engine on the controller before returning.
            state.dispatch_query(request.clone());
            query::query_view::query_completed(
                &mut state,
                request.generation,
                Err(my_dbms_ffi::ExplorerError::Connection),
            );
            match state.query_model.controller.state() {
                query::QueryConsoleState::Failed { message, .. } => message.clone(),
                other => panic!("expected failed query state, got {other:?}"),
            }
        }

        let d1 = dispatched_connection_error(ProfileEngine::D1);
        assert!(
            d1.contains("Cloudflare D1"),
            "expected Cloudflare D1 error copy, got {d1:?}"
        );
        let mysql = dispatched_connection_error(ProfileEngine::MySql);
        assert!(
            !mysql.contains("Cloudflare D1") && mysql.contains("connection"),
            "MySQL must keep the generic connection copy, got {mysql:?}"
        );
    }

    #[test]
    fn explain_dispatch_records_profile_engine_for_error_copy() {
        fn dispatched_explain_error(engine: ProfileEngine) -> String {
            let mut state = State::default();
            state.profiles.push(ConnectionProfileRecord {
                id: "wired-profile".into(),
                name: "Synthetic".into(),
                host: String::new(),
                port: 0,
                username: String::new(),
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine,
                d1_account_id: None,
            });
            state.profile = Some("wired-profile".into());
            state.database = Some("tenant".into());

            let request = match state.query_model.controller.prepare_explain(
                &query::QueryContext {
                    profile_id: "wired-profile".into(),
                    database: "tenant".into(),
                    access_mode: ProfileAccessMode::ReadOnly,
                },
                "SELECT 1".into(),
                false,
            ) {
                query::PrepareExplain::Dispatch(request) => request,
                _ => unreachable!(),
            };
            // No engine is installed, so dispatch only records the profile's
            // engine on the controller before returning.
            state.dispatch_explain(request.clone());
            query::query_view::explain_completed(
                &mut state,
                request.generation,
                Err(my_dbms_ffi::ExplorerError::Connection),
            );
            state
                .query_model
                .controller
                .explain_error()
                .unwrap_or_default()
                .to_owned()
        }

        let d1 = dispatched_explain_error(ProfileEngine::D1);
        assert!(
            d1.contains("Cloudflare D1"),
            "expected Cloudflare D1 error copy, got {d1:?}"
        );
        let mysql = dispatched_explain_error(ProfileEngine::MySql);
        assert!(
            !mysql.contains("Cloudflare D1") && mysql.contains("connection"),
            "MySQL must keep the generic connection copy, got {mysql:?}"
        );
    }

    #[test]
    fn same_context_tab_switch_rejects_late_query_without_dropping_saved_result() {
        let mut state = State::default();
        state.profiles.push(ConnectionProfileRecord {
            id: "profile-a".into(),
            name: "Synthetic A".into(),
            host: "a.invalid".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        });
        state.profile = Some("profile-a".into());
        state.database = Some("tenant-a".into());
        tabs_host::initialize(&mut state, None);
        state.tabs.as_mut().unwrap().active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile-a".into()),
            database: Some("tenant-a".into()),
            table: None,
        };
        state.route = Route::Sql;
        state.query_model.editor.text = "SELECT 1".into();
        let result_page = no_primary_key_page("accepted-result");
        state.query_prepared = grid::prepare_page("query:accepted", &result_page, None).ok();
        state.install_query_page(result_page);
        state.query_model.message = "Accepted result".into();

        let request = match state.query_model.controller.prepare(
            &query::QueryContext {
                profile_id: "profile-a".into(),
                database: "tenant-a".into(),
                access_mode: ProfileAccessMode::ReadOnly,
            },
            "SELECT 2",
            0,
            query::StatementSelection::All,
            25,
        ) {
            query::PrepareQuery::Dispatch(request) => request,
            _ => unreachable!(),
        };
        let host_generation = next_generation(&mut state.query_generation);
        let controller_generation = request.generation;
        let context_key = ("profile-a".to_owned(), "tenant-a".to_owned());
        let original_tab = state.tabs.as_ref().unwrap().active().id.clone();

        tabs_host::add(&mut state);
        assert!(!query_completion_is_current(
            &state,
            &context_key,
            &original_tab,
            host_generation,
            controller_generation,
        ));
        let retained = state
            .query_tab_runtime
            .get(&original_tab)
            .expect("inactive accepted result remains retained");
        assert_eq!(retained.grid.row_count(), 1);
        assert_eq!(retained.message, "Accepted result");
        assert!(request.token.is_cancelled());
    }

    #[test]
    fn route_controls_switch_mounted_views_with_real_pointer_events() {
        let mut runtime = Runtime::new(
            State::default(),
            view,
            (1280.0, 800.0),
            Env::new(false, 1.0),
        );
        click_element(&mut runtime, "route-sql");
        assert_eq!(runtime.state.route, Route::Sql);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sql-editor")));
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("sql-results-splitter")));
        runtime.state.query_model.editor.text = "SELECT 7;".into();
        click_element(&mut runtime, "route-settings");
        assert_eq!(runtime.state.route, Route::Settings);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("settings-panel")));
        click_element(&mut runtime, "route-browse");
        assert_eq!(runtime.state.route, Route::Browse);
        assert_eq!(runtime.state.query_model.editor.text, "SELECT 7;");
    }

    #[test]
    fn auto_refresh_stop_control_turns_refresh_off() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        browse_refresh_host::poll_at(&mut state, browse_refresh_host::monotonic_now());
        state.browse_refresh.set_interval_next();
        assert!(state.browse_refresh.is_on());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-auto-refresh-stop")));
        runtime.update(|state, _| state.browse_refresh.set_interval_off());
        assert!(!runtime.state.browse_refresh.is_on());
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.elements().iter().any(|element| {
            !element.exiting && element.key.as_deref() == Some("browse-auto-refresh-stop")
        }));
    }

    #[test]
    fn stop_during_auto_refresh_releases_ticket_and_next_tick_fires() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        browse_refresh_host::poll_at(&mut state, browse_refresh_host::monotonic_now());
        state.browse_refresh.set_interval_next();
        let armed_at = browse_refresh_host::monotonic_now();
        assert!(state.browse_refresh.is_on());

        // The tick hands a ticket to the in-flight page request.
        assert!(browse_refresh_host::poll_at(
            &mut state,
            armed_at + Duration::from_secs(5)
        ));
        state.loading = true;

        stop_page_load(&mut state);
        assert!(!state.loading);

        // The abandoned request never completes, so Stop must release its
        // ticket or every later tick stays InFlight.
        assert!(browse_refresh_host::poll_at(
            &mut state,
            armed_at + Duration::from_secs(10)
        ));
    }

    #[test]
    fn stop_releases_the_pending_auto_refresh_flag() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.loading = true;
        state.auto_refresh_pending = Some(state.page_generation);
        assert!(state.auto_refresh_pending.is_some());

        stop_page_load(&mut state);

        assert_eq!(state.auto_refresh_pending, None);
        assert!(!state.loading);
    }

    #[test]
    fn invalidating_query_context_resets_running_message_and_error() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.route = Route::Sql;
        state.query_model.message = "Running query…".into();
        state.query_model.error = Some("query blew up".into());
        state.query_model.last_run_from_selection = true;
        invalidate_query_context(&mut state);
        assert_eq!(
            state.query_model.message,
            "Write a query and press Command-Return"
        );
        assert!(state.query_model.error.is_none());
        assert!(state.query_model.active_token.is_none());
        assert!(
            !state.query_model.last_run_from_selection,
            "context changes clear the selection-run marker"
        );
    }

    #[test]
    fn stop_cancels_exact_row_count_but_keeps_the_estimate() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let context = row_count_host::CountContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            table: "fixture_events".into(),
            session_id: tabs_host::active_session_id(&state),
        };
        let estimate = state
            .row_count
            .set_context(Some(context), vec![])
            .expect("first context starts an estimate");
        let estimate_value = row_count_host::CountValue {
            value: 1_234,
            is_exact: false,
        };
        assert!(state
            .row_count
            .complete_worker(estimate.completion(Ok(estimate_value))));
        assert!(state.row_count.state().offers_exact_count());

        let exact = state
            .row_count
            .exact_request()
            .expect("an estimate offers an exact count");
        assert!(state.row_count.is_resolving_exact_count());

        state.loading = true;
        stop_page_load(&mut state);

        assert!(!state.row_count.is_resolving_exact_count());
        assert!(!state.row_count.complete_worker(exact.completion(Ok(
            row_count_host::CountValue {
                value: 1_200,
                is_exact: true,
            }
        ))));
        assert_eq!(
            state.row_count.state(),
            row_count_host::RowCountState::Available(estimate_value)
        );
    }

    #[test]
    fn stop_clears_only_the_matching_deferred_recent_visit() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.pending_recent_visit = Some((
            "fixture-profile".into(),
            "fixture_database".into(),
            "fixture_events".into(),
        ));
        state.loading = true;
        stop_page_load(&mut state);
        assert!(state.pending_recent_visit.is_none());

        state.pending_recent_visit = Some((
            "fixture-profile".into(),
            "fixture_database".into(),
            "other_table".into(),
        ));
        state.loading = true;
        stop_page_load(&mut state);
        assert!(state.pending_recent_visit.is_some());
    }

    #[test]
    fn stop_loading_help_describes_the_page_fetch() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.loading = true;
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let stop = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-stop-loading"))
            .expect("stop control is mounted");
        assert_eq!(stop.help.as_deref(), Some("Stop loading this page"));
    }

    #[test]
    fn explain_dispatch_without_an_engine_does_not_leave_running_latched() {
        let mut state = State::default();
        let context = query::QueryContext {
            profile_id: "profile-1".into(),
            database: "tenant".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request =
            match state
                .query_model
                .controller
                .prepare_explain(&context, "SELECT 1".into(), false)
            {
                query::PrepareExplain::Dispatch(request) => request,
                other => panic!("unexpected: {other:?}"),
            };
        assert!(state.query_model.controller.explain_running());
        assert!(state.engine.is_none());

        state.dispatch_explain(request);
        assert!(!state.query_model.controller.explain_running());
        assert!(state.query_model.controller.explain_error().is_some());
    }

    #[test]
    fn mounted_query_dispatch_without_an_engine_settles_running_with_the_cause() {
        let mut state = State::default();
        state.profiles.push(ConnectionProfileRecord {
            id: "profile-1".into(),
            name: "Synthetic".into(),
            host: "a.invalid".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        });
        state.profile = Some("profile-1".into());
        state.database = Some("tenant".into());
        state.route = Route::Sql;
        state.query_model.editor = TextEdit::new("SELECT 1");
        assert!(state.engine.is_none());

        let mut runtime = Runtime::new(state, view, (1000.0, 720.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        click_element(&mut runtime, "query-run-current");

        let model = &runtime.state.query_model;
        assert!(
            !matches!(
                model.controller.state(),
                query::QueryConsoleState::Running { .. }
            ),
            "an undispatched run must not stay latched as Running"
        );
        assert!(matches!(
            model.controller.state(),
            query::QueryConsoleState::Failed { .. }
        ));
        assert!(
            model.message.contains("engine is unavailable"),
            "message must name the cause, got {:?}",
            model.message
        );
        assert!(model.error.is_some());
        assert!(model.active_token.is_none());
    }

    #[test]
    fn alert_owns_escape_before_global_comparison_and_quality_overlays() {
        let mut state = State::default();
        state.diagnostics.confirmation = Some(diagnostics_host::Confirmation::Start);
        state.overview.data_quality.open = true;
        state.compare_open = true;
        assert!(!route_escape(&mut state, None));
        assert!(state.overview.data_quality.open);
        assert!(state.compare_open);
    }

    #[test]
    fn copy_and_background_refresh_toasts_are_supplementary() {
        let mut state = State::default();
        toast_copy_done(&mut state, "Rows copied");
        toast_refresh_failed(&mut state);
        assert_eq!(state.toasts.records.len(), 2);
        assert_eq!(state.toasts.records[0].title, "Rows copied");
        assert_eq!(state.toasts.records[1].title, "Refresh failed");
        assert!(state.toasts.records[1].description.is_some());
    }

    #[test]
    fn cmd_arrow_page_shortcuts_are_browse_only_and_modal_safe() {
        let mut state = State::default();
        state.route = Route::Browse;
        state.table = Some("events".into());
        let mut tx = Tx::default();
        let next = rune::KeyEvent {
            key: Key::Right,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        };
        let previous = rune::KeyEvent {
            key: Key::Left,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        };
        assert!(copy_shortcut(&mut state, &next, &mut tx));
        let advanced = state.browse.offset;
        assert!(advanced > 0);
        assert!(copy_shortcut(&mut state, &previous, &mut tx));
        assert!(state.browse.offset < advanced);

        state.palette_open = true;
        let before = state.browse.offset;
        assert!(!copy_shortcut(&mut state, &next, &mut tx));
        assert_eq!(state.browse.offset, before);
    }

    #[test]
    fn settings_without_an_engine_show_a_retry_state_instead_of_a_spinner() {
        let mut state = State::default();
        assert!(state.engine.is_none());
        show_settings(&mut state, &mut Tx::default());
        assert_eq!(state.route, Route::Settings);
        assert!(!state.settings.loading);
        assert!(state.settings.load_failed);
        assert!(state.settings.message.contains("Retry"));

        let retry = state.settings.begin_load();
        assert!(state.settings.loading);
        assert!(!state.settings.load_failed);
        assert!(matches!(retry, settings_view::SettingsAction::Load { .. }));
    }

    #[test]
    fn global_chords_do_not_fire_behind_root_overlays() {
        let mut state = State::default();
        state.palette_open = true;
        let mut tx = Tx::default();
        let event = rune::KeyEvent {
            key: Key::Command('k'),
            mods: rune::Mods::default(),
        };
        assert!(!copy_shortcut(&mut state, &event, &mut tx));
        assert!(
            state.palette_open,
            "the open palette is not stacked or toggled"
        );

        state.palette_open = false;
        assert!(copy_shortcut(&mut state, &event, &mut tx));
        assert!(state.palette_open);

        state.palette_open = false;
        state.cheat_sheet_open = true;
        let diagnostics_event = rune::KeyEvent {
            key: Key::Text('d'.into()),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        };
        assert!(!copy_shortcut(&mut state, &diagnostics_event, &mut tx));
        assert!(state.cheat_sheet_open);
    }

    #[test]
    fn open_in_new_console_tab_prefills_exact_sql_without_running() {
        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        let old_id = state.tabs.as_ref().unwrap().active().id.clone();
        state.route = Route::Sql;
        let exact = "SELECT  1;\n-- produced this result  ";
        state.query_model.last_run_sql = exact.into();
        state.query_model.editor = rune::TextEdit::new("old draft");
        let before_count = state.tabs.as_ref().unwrap().tabs().len();
        let before_generation = state.query_generation;

        query::query_view::open_in_new_console_tab(&mut state);

        let tabs = state.tabs.as_ref().unwrap();
        assert_eq!(tabs.tabs().len(), before_count + 1);
        let new_tab = tabs.active();
        assert_eq!(new_tab.route, "sql");
        assert_eq!(new_tab.sql, exact);
        assert_eq!(state.route, Route::Sql);
        assert_eq!(state.query_model.editor.text, exact);
        assert!(state.query_model.last_run_sql.is_empty());
        assert!(state.query_model.run_started_at.is_none());
        assert!(state.query_model.active_token.is_none());
        assert_ne!(state.query_generation, before_generation);

        tabs_host::select(&mut state, &old_id, &mut Tx::default());
        assert_eq!(state.query_model.editor.text, "old draft");
        assert_eq!(state.route, Route::Sql);
    }

    #[test]
    fn app_kit_reuses_cached_kit_and_repairs_process_theme_accessor() {
        let mut state = State::default();
        state.settings.settings.theme_mode = settings::ThemeMode::Light;
        let light = app_kit(&state, false);
        assert!(!light.dark);
        assert_eq!(
            settings_view::appearance::active_theme_mode(),
            settings::ThemeMode::Light
        );
        let same = app_kit(&state, false);
        assert_eq!(same.c.text_accent, light.c.text_accent);

        // A different host may overwrite the process-wide accessor; a cache hit
        // must still restore it from the persisted preference.
        settings_view::appearance::set_active_theme_mode(settings::ThemeMode::Dark);
        let _ = app_kit(&state, false);
        assert_eq!(
            settings_view::appearance::active_theme_mode(),
            settings::ThemeMode::Light
        );

        state.settings.settings.theme_mode = settings::ThemeMode::Dark;
        let dark = app_kit(&state, false);
        assert!(dark.dark);
        assert_eq!(
            settings_view::appearance::active_theme_mode(),
            settings::ThemeMode::Dark
        );
        state.settings.settings.theme_mode = settings::ThemeMode::System;
        let _ = app_kit(&state, false);
    }

    #[test]
    fn shell_poll_reuses_cached_profile_ids_and_retains_exact_contexts() {
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-02".into());
        state.database = Some("tenant_02".into());
        state.tables = vec!["events".into()];
        let mut tx = Tx::default();
        startup_host::record_recent_visited_table(
            &mut state,
            "fixture-profile-02",
            "tenant_02",
            "events",
        );
        assert_eq!(table_sidebar_navigation::recent_names(&state), ["events"]);

        shell_poll(&mut state, 0.0, &mut tx);
        assert_eq!(state.recent_table_profile_ids.len(), state.profiles.len());
        assert_eq!(table_sidebar_navigation::recent_names(&state), ["events"]);

        state
            .profiles
            .retain(|profile| profile.id != "fixture-profile-02");
        shell_poll(&mut state, 0.0, &mut tx);
        assert!(
            table_sidebar_navigation::recent_names(&state).is_empty(),
            "a removed profile's context must be dropped"
        );

        state.profiles = connections::fixture_state().profiles;
        startup_host::record_recent_visited_table(
            &mut state,
            "fixture-profile-02",
            "tenant_02",
            "events",
        );
        shell_poll(&mut state, 0.0, &mut tx);
        assert_eq!(table_sidebar_navigation::recent_names(&state), ["events"]);
    }

    #[test]
    fn shell_poll_schedules_an_idle_native_wake_for_armed_auto_refresh() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let now = browse_refresh_host::monotonic_now();
        browse_refresh_host::poll_at(&mut state, now);
        state.browse_refresh.set_interval_next();

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.poll = Some(shell_poll);
        assert!(!runtime.frame(0.0));
        assert!(
            !runtime.animating,
            "the scheduled refresh should not spin frames"
        );
        let wake = runtime
            .wake_deadline()
            .expect("shell poll arms the next monotonic refresh deadline");
        assert!(wake > 4.9 && wake <= 5.0, "unexpected wake delay: {wake}");
    }

    #[test]
    fn hidden_window_stops_polls_and_resumes_with_exactly_one_refresh() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let start = browse_refresh_host::monotonic_now();
        // Arm a 5 s cadence and let one poll arm its first due time.
        assert!(!browse_refresh_host::poll_at(&mut state, start));
        state.browse_refresh.set_interval_next();
        assert!(!browse_refresh_host::poll_at(&mut state, start));

        let mut tx = Tx::default();
        window_visibility(&mut state, false, &mut tx);
        assert!(state.window_hidden_since.is_some());
        let much_later = start + Duration::from_secs(30);
        assert!(
            !browse_refresh_host::poll_at(&mut state, much_later),
            "no page request while hidden"
        );

        window_visibility(&mut state, true, &mut tx);
        assert_eq!(state.window_hidden_since, None);
        assert!(
            browse_refresh_host::poll_at(&mut state, much_later),
            "exactly one refresh resumes"
        );
        assert!(
            !browse_refresh_host::poll_at(&mut state, much_later + Duration::from_secs(1)),
            "no burst of catch-up ticks"
        );
    }

    #[test]
    fn toasts_keep_their_remaining_time_across_a_hidden_window() {
        let mut host = toast_host::Host::default();
        let now = Duration::from_secs(100);
        host.push("notice", None, now);
        let deadline = host.records[0].deadline;
        host.resume_after_hidden(Some(now), now + Duration::from_secs(30));
        assert_eq!(
            host.records[0].deadline,
            deadline + Duration::from_secs(30),
            "a 30 s hidden window gives the toast its 30 s back"
        );
        host.resume_after_hidden(None, now + Duration::from_secs(60));
        assert_eq!(
            host.records[0].deadline,
            deadline + Duration::from_secs(30),
            "a visible window shifts nothing"
        );
    }

    #[test]
    fn saved_theme_mode_is_applied_before_the_first_frame() {
        let mut state = State::default();
        apply_startup_theme(&mut state, Some("dark"));
        assert_eq!(
            state.settings.settings.theme_mode,
            settings::ThemeMode::Dark
        );
        assert_eq!(state.settings.theme_input, settings::ThemeMode::Dark);
        apply_startup_theme(&mut state, None);
        assert_eq!(
            state.settings.settings.theme_mode,
            settings::ThemeMode::DEFAULT
        );
    }

    #[test]
    fn shell_poll_schedules_an_idle_native_wake_for_settings_autosave() {
        let mut state = State::default();
        state.route = Route::Settings;
        state.settings_loaded = true;
        state.settings.poll_autosave(0.0);
        state.settings.settings.startup_mode = settings::StartupMode::Fresh;

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.poll = Some(shell_poll);
        assert!(!runtime.frame(0.0));
        assert!(
            !runtime.animating,
            "debounced settings should not spin frames"
        );
        let wake = runtime
            .wake_deadline()
            .expect("settings autosave arms a monotonic wake");
        assert!(wake > 0.19 && wake <= 0.2, "unexpected wake delay: {wake}");
    }

    #[test]
    fn export_completion_mounts_a_supplementary_toast_without_replacing_footer_status() {
        let mut state = State::default();
        state.status = "Selected rows exported".into();
        toast_export_succeeded(&mut state);
        assert_eq!(state.status, "Selected rows exported");
        assert_eq!(state.toasts.records.len(), 1);
        assert_eq!(state.toasts.records[0].title, "Selected rows exported");
        assert!(state.toasts.records[0].description.is_none());

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("toast-region")),
            "toast region mounted in the root overlay"
        );
        assert!(
            elements.iter().any(|e| {
                e.role == "status" && e.label.as_deref() == Some("Selected rows exported")
            }),
            "toast title is exposed through accessibility"
        );
    }

    #[test]
    fn toast_host_caps_the_stack_at_three_evicting_the_oldest() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        let first = state.toasts.push("first", None, now);
        state.toasts.push("second", None, now);
        state.toasts.push("third", None, now);
        let fourth = state.toasts.push("fourth", None, now);
        assert_eq!(state.toasts.records.len(), 3);
        assert_eq!(state.toasts.records.front().unwrap().sequence, first + 1);
        assert_eq!(state.toasts.records.back().unwrap().sequence, fourth);
        assert!(state.toasts.records.iter().all(|r| r.title != "first"));
    }

    #[test]
    fn shell_poll_dismisses_expired_toasts_and_arms_the_next_deadline() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        state.toasts.push("live", None, now);
        state.toasts.records.push_front(toast_host::ToastRecord {
            sequence: 999,
            key: "toast-expired".into(),
            title: "expired".into(),
            description: None,
            deadline: now,
        });
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.poll = Some(shell_poll);
        runtime.frame(0.0);
        assert_eq!(runtime.state.toasts.records.len(), 1);
        assert_eq!(runtime.state.toasts.records[0].title, "live");
        let wake = runtime
            .wake_deadline()
            .expect("the remaining toast arms a native wake");
        assert!(wake > 2.8 && wake <= 3.0, "unexpected toast wake: {wake}");
    }

    #[test]
    fn synchronous_actions_do_not_raise_toasts() {
        let mut state = State::default();
        state.export_include_headers = !state.export_include_headers;
        assert!(state.toasts.records.is_empty());
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(
            !runtime.elements().iter().any(|e| e
                .key
                .as_deref()
                .is_some_and(|key| { key.starts_with("toast-") && key != "toast-region" })),
            "a synchronous-only change mounts no toast"
        );
    }

    #[test]
    fn toast_motion_is_disabled_under_reduced_motion() {
        assert_eq!(
            toast_host::motion_for(false),
            toast_host::ToastMotion::Entrance
        );
        assert_eq!(
            toast_host::motion_for(true),
            toast_host::ToastMotion::Immediate
        );

        // The root view reads the environment's preference and still mounts the toast.
        fn reduced_view(s: &State, cx: &mut Cx<State>) -> El {
            cx.reduced_motion(true);
            view(s, cx)
        }
        let mut state = State::default();
        toast_export_succeeded(&mut state);
        let mut reduced = Runtime::new(state, reduced_view, (900.0, 620.0), Env::new(true, 1.0));
        reduced.frame(0.0);
        assert!(
            reduced.reduced_motion,
            "the environment's reduced-motion flag reaches the runtime"
        );
        assert!(
            reduced
                .elements()
                .iter()
                .any(|e| e.label.as_deref() == Some("Selected rows exported")),
            "the toast still mounts under reduced motion"
        );
    }

    fn toast_chord_event() -> rune::KeyEvent {
        let mut mods = rune::Mods::default();
        mods.cmd = true;
        mods.shift = true;
        rune::KeyEvent {
            key: rune::Key::Command('\''),
            mods,
        }
    }

    #[test]
    fn toast_focus_chord_is_the_single_catalog_entry() {
        let chord = keybind_catalog::Chord::cmd_shift("'");
        assert_eq!(
            keybind_catalog::all()
                .iter()
                .filter(|entry| entry.chords.contains(&chord))
                .count(),
            1,
            "Cmd+Shift+' must appear exactly once in the single keybinding table"
        );
        assert!(toast_focus_chord(&toast_chord_event()));
    }

    #[test]
    fn toast_focus_chord_focuses_newest_and_tab_cycles() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        state.toasts.push("older", None, now);
        state.toasts.push("newest", None, now);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime.key(toast_chord_event());
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.toasts.focus.active);
        assert_eq!(runtime.state.toasts.focus.sequence, Some(2));
        let anchor = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("toast-focus-anchor"))
            .expect("focus anchor mounted on the newest toast");
        assert!(anchor.focused, "the newest toast owns keyboard focus");
        assert_eq!(anchor.label.as_deref(), Some("Notification: newest"));

        // Headless Rune consumes synthetic Tab in native focus navigation before
        // app key handlers; exercise the same cycle entry point the anchor uses.
        assert!(runtime.state.toasts.cycle(true));
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.toasts.focus.sequence,
            Some(1),
            "Tab wraps to the oldest toast"
        );
    }

    #[test]
    fn toast_focus_chord_is_a_noop_without_toasts() {
        let mut runtime = Runtime::new(State::default(), view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime.key(toast_chord_event());
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.state.toasts.focus.active);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("toast-focus-anchor")));
    }

    #[test]
    fn toast_focus_chord_does_not_steal_from_text_input() {
        let mut state = State::default();
        state.grid_find_text.focused = true;
        state
            .toasts
            .push("note", None, browse_refresh_host::monotonic_now());
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime.key(toast_chord_event());
        runtime.frame(1.0 / 60.0);
        assert!(
            !runtime.state.toasts.focus.active,
            "the find field keeps focus"
        );
    }

    #[test]
    fn shift_tab_cycles_back_and_escape_returns_origin() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        for title in ["one", "two", "three"] {
            state.toasts.push(title, None, now);
        }
        assert!(state.toasts.focus_newest(Some("browse-grid".into())));
        assert_eq!(state.toasts.focus.sequence, Some(3));
        assert!(state.toasts.cycle(true));
        assert_eq!(
            state.toasts.focus.sequence,
            Some(1),
            "forward wraps to oldest"
        );
        assert!(state.toasts.cycle(false));
        assert_eq!(
            state.toasts.focus.sequence,
            Some(3),
            "backward wraps to newest"
        );
        assert!(state.toasts.focus_within(Some("toast-focus-anchor")));

        let mut tx = Tx::default();
        assert!(state.toasts.release(&mut tx));
        assert!(!state.toasts.focus.active);
        assert!(state.toasts.focus.origin.is_none());
        assert!(!state.toasts.cycle(true), "released focus cannot cycle");
    }

    #[test]
    fn toast_escape_preserves_modal_priority() {
        let mut state = State::default();
        state
            .toasts
            .push("note", None, browse_refresh_host::monotonic_now());
        state.toasts.focus_newest(Some("browse-grid".into()));
        assert!(matches!(
            escape_state(&state, Some("toast-focus-anchor")).resolve(),
            escape_routing::Action::None
        ));
        state.palette_open = true;
        assert!(
            !matches!(
                escape_state(&state, Some("toast-focus-anchor")).resolve(),
                escape_routing::Action::None
            ),
            "an open command palette keeps its Escape priority over toast focus"
        );
    }

    #[test]
    fn focused_toast_pauses_auto_dismiss() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        state.toasts.push("note", None, now);
        state.toasts.focus_newest(None);
        let mut tx = Tx::default();
        let after_ttl = now + Duration::from_secs(4);
        assert!(!state.toasts.poll(after_ttl, &mut tx));
        assert_eq!(state.toasts.records.len(), 1, "focused toast stays put");
        assert!(state.toasts.release(&mut tx));
        assert!(state.toasts.poll(after_ttl, &mut tx));
        assert!(
            state.toasts.records.is_empty(),
            "expiry resumes after release"
        );
    }

    #[test]
    fn toast_focus_does_not_survive_eviction_of_its_record() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        let first = state.toasts.push("first", None, now);
        state.toasts.focus_newest(None);
        assert_eq!(state.toasts.focus.sequence, Some(first));
        for title in ["second", "third", "fourth"] {
            state.toasts.push(title, None, now);
        }
        assert_eq!(state.toasts.records.len(), 3);
        assert!(
            !state.toasts.focus.active,
            "evicting the focused toast releases focus"
        );
        assert!(state.toasts.focus.sequence.is_none());
        assert!(!state.toasts.cycle(true));
    }

    #[test]
    fn dismissing_the_focused_toast_releases_focus_without_retargeting() {
        let mut state = State::default();
        let now = browse_refresh_host::monotonic_now();
        state.toasts.push("one", None, now);
        let focused = state.toasts.push("two", None, now);
        state.toasts.focus_newest(None);
        assert_eq!(state.toasts.focus.sequence, Some(focused));
        state.toasts.dismiss(focused);
        assert!(!state.toasts.focus.active);
        assert_eq!(state.toasts.records.len(), 1);
        assert_eq!(state.toasts.records[0].title, "one");
    }

    #[test]
    fn paused_expired_toast_still_arms_a_wake() {
        let mut state = State::default();
        state
            .toasts
            .push("note", None, browse_refresh_host::monotonic_now());
        state.toasts.focus_newest(None);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.poll = Some(shell_poll);
        runtime.frame(0.0);
        runtime.state.toasts.records[0].deadline = browse_refresh_host::monotonic_now();
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.toasts.records.len(),
            1,
            "paused toast is retained"
        );
        assert!(
            runtime.wake_deadline().is_some(),
            "a retained expired toast keeps a wake so it can dismiss after focus leaves"
        );
    }

    #[test]
    fn toast_close_and_anchor_expose_accessibility_labels() {
        let mut state = State::default();
        state
            .toasts
            .push("Saved", None, browse_refresh_host::monotonic_now());
        state.toasts.focus_newest(None);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|e| e.role == "status" && e.label.as_deref() == Some("Saved")),
            "the toast keeps its accessible name"
        );
        let close = elements
            .iter()
            .find(|e| e.role == "button" && e.label.as_deref() == Some("Close"))
            .expect("the close button carries a VoiceOver label");
        assert!(close.focusable);
        let anchor = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("toast-focus-anchor"))
            .expect("focus anchor is mounted");
        assert_eq!(anchor.label.as_deref(), Some("Notification: Saved"));
    }

    #[test]
    fn settings_autosave_survives_leaving_settings_before_deadline() {
        let mut state = State::default();
        state.route = Route::Settings;
        state.settings_loaded = true;
        state.settings.poll_autosave(0.0);
        state.settings.settings.startup_mode = settings::StartupMode::Fresh;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.poll = Some(shell_poll);
        runtime.frame(0.0);
        runtime.state.route = Route::Browse;
        runtime.frame(0.1);
        assert!(runtime.wake_deadline().is_some());
        runtime.frame(0.21);
        assert!(runtime.state.settings.saving);
        assert_eq!(runtime.state.route, Route::Browse);
    }

    fn type_into(runtime: &mut Runtime<State>, text: &str) {
        for (index, ch) in text.chars().enumerate() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Default::default(),
            });
            runtime.frame((index + 1) as f64 / 60.0);
        }
    }

    fn command(runtime: &mut Runtime<State>, key: char) {
        runtime.key(KeyEvent {
            key: Key::Command(key),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn shortcut_command_r_applies_the_filter_draft_and_refetches() {
        let artifact_dir =
            std::env::temp_dir().join(format!("mydbms-rune-command-r-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        let engine = ExplorerEngine::open(
            artifact_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("isolated test engine");

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(engine);
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        state.browse.offset = 25;
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        command(&mut runtime, 'r');
        assert!(runtime.state.page_generation > before);
        assert_eq!(runtime.state.browse.offset, 0);
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(runtime.state.browse.filters[0].column, "event");
        assert_eq!(
            runtime.state.filter_editor.applied,
            runtime.state.browse.filters
        );
        assert_eq!(runtime.state.status, filter_host::FILTER_APPLIED_STATUS);
    }

    #[test]
    fn mounted_command_r_clears_an_applied_filter_when_its_value_is_emptied() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-clear-filter"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        command(&mut runtime, 'r');
        assert_eq!(runtime.state.browse.filters.len(), 1);

        // The mounted value field was cleared: the draft is empty even though
        // the row itself is still enabled.
        runtime.state.filter_editor.rows[0]
            .value_edit
            .replace_text(String::new());
        runtime.state.filter_editor.rows[0].value_draft = Some(String::new());
        runtime.state.filter_editor.rows[0].enabled = true;
        let before_clear = runtime.state.page_generation;

        command(&mut runtime, 'r');

        assert!(runtime.state.browse.filters.is_empty());
        assert!(runtime.state.filter_editor.applied.is_empty());
        assert!(runtime.state.filter_editor.validation.is_none());
        assert!(runtime.state.page_generation > before_clear);
        assert_eq!(runtime.state.browse.offset, 0);
    }

    #[test]
    fn mounted_command_r_from_grid_find_still_applies_the_filter_draft() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-grid-find"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        state.browse.offset = 25;
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime.key(KeyEvent {
            key: Key::Command('f'),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.grid_find_text.focused);

        runtime.key(KeyEvent {
            key: Key::Command('r'),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);

        assert!(runtime.state.grid_find_text.focused);
        assert!(runtime.state.page_generation > before);
        assert_eq!(runtime.state.browse.offset, 0);
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(runtime.state.browse.filters[0].column, "event");
        assert_eq!(
            runtime.state.filter_editor.applied,
            runtime.state.browse.filters
        );
        assert_eq!(runtime.state.status, filter_host::FILTER_APPLIED_STATUS);
    }

    #[test]
    fn mounted_command_enter_from_query_results_runs_the_current_statement() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        state.engine = Some(isolated_test_engine("global-command-enter"));
        // The real app always has an active handle. Install one so dispatch
        // hands the run to a worker instead of settling it as undispatched.
        let sink = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));
        let mut runtime = Runtime::new(state, view, (1000.0, 720.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        click_element(&mut runtime, "query-grid");
        assert!(!runtime.state.query_model.editor.focused);

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert!(runtime
            .state
            .query_model
            .last_run_sql
            .contains("SELECT id, email FROM customers WHERE id = 42"));
        assert!(matches!(
            runtime.state.query_model.controller.state(),
            query::QueryConsoleState::Running { .. }
        ));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        drop(sink);
    }

    #[test]
    fn mounted_command_shift_k_requests_diagnostics_clear_without_opening_palette() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        runtime.key(KeyEvent {
            key: Key::Command('k'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert_eq!(
            runtime.state.diagnostics.confirmation,
            Some(diagnostics_host::Confirmation::Clear)
        );
        assert!(!runtime.state.palette_open);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("command-palette-overlay")));
    }

    #[test]
    fn mounted_command_r_with_scratchpad_open_applies_filter_and_keeps_panel() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-scratchpad"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        state.scratchpad_open = true;
        state.browse.offset = 25;
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        command(&mut runtime, 'r');

        assert!(runtime.state.scratchpad_open);
        assert!(runtime.state.page_generation > before);
        assert_eq!(runtime.state.status, filter_host::FILTER_APPLIED_STATUS);

        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            !runtime.state.scratchpad_open,
            "Escape still hides the non-modal scratchpad through its own route"
        );
    }

    #[test]
    fn mounted_ctrl_tab_with_toast_focus_cycles_tabs_not_toasts() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::add(&mut state);
        let initial_tab = state.tabs.as_ref().unwrap().active().id.clone();
        let now = browse_refresh_host::monotonic_now();
        state.toasts.push("older", None, now);
        let newest = state.toasts.push("newest", None, now);
        state.toasts.focus_newest(None);

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("toast-focus-anchor") && e.focused));

        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: rune::Mods {
                ctrl: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert_ne!(
            runtime.state.tabs.as_ref().unwrap().active().id,
            initial_tab,
            "Ctrl-Tab must reach the tab-cycle handler"
        );
        assert_eq!(
            runtime.state.toasts.focus.sequence,
            Some(newest),
            "the focused toast must not cycle on Ctrl-Tab"
        );
    }

    #[test]
    fn mounted_command_enter_from_query_find_runs_the_current_statement() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        state.engine = Some(isolated_test_engine("global-command-enter-query-find"));
        let sink = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));
        let mut runtime = Runtime::new(state, view, (1000.0, 720.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        command(&mut runtime, 'f');
        assert!(runtime.state.query_find_text.focused);
        assert_eq!(runtime.state.route, Route::Sql);

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert!(
            runtime
                .state
                .query_model
                .last_run_sql
                .contains("SELECT id, email FROM customers WHERE id = 42"),
            "sql={:?} msg={:?} err={:?} focused={:?}",
            runtime.state.query_model.last_run_sql,
            runtime.state.query_model.message,
            runtime.state.query_model.error,
            runtime.state.query_find_text.focused
        );
        assert!(runtime.state.query_find_text.focused);
    }

    #[test]
    fn mounted_diagnostics_search_focus_blocks_global_chords() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.route = Route::Diagnostics;
        state.diagnostics.open();
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        click_element(&mut runtime, "diagnostics-search");
        assert!(runtime.state.diagnostics.search.focused);

        let shift_cmd = || rune::Mods {
            cmd: true,
            shift: true,
            ..Default::default()
        };
        runtime.key(KeyEvent {
            key: Key::Command('p'),
            mods: shift_cmd(),
        });
        runtime.frame(1.0 / 60.0);
        runtime.key(KeyEvent {
            key: Key::Command('f'),
            mods: shift_cmd(),
        });
        runtime.frame(1.0 / 60.0);

        assert_eq!(
            runtime.state.diagnostics.model.state,
            diagnostics::CaptureState::Off
        );
        assert_eq!(runtime.state.diagnostics.confirmation, None);
        assert!(!runtime.state.diagnostics.model.filter.failures_only);
        assert!(runtime.state.diagnostics.take_effect().is_none());
    }

    #[test]
    fn shortcut_command_r_and_apply_button_refresh_while_keeping_an_invalid_draft() {
        type Outcome = (bool, Vec<TableFilterInput>, bool, Vec<TableFilterInput>);
        let run = |label: &str,
                   applied: Vec<TableFilterInput>,
                   draft: filter_editor::FilterRowDraft,
                   by_button: bool|
         -> Outcome {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.engine = Some(isolated_test_engine(label));
            let columns = state.grid.column_metadata();
            state.browse.filters = applied.clone();
            state.filter_editor.restore(&columns, &applied, &[draft]);
            let before = state.page_generation;
            let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
            runtime.on_key = Some(copy_shortcut);
            runtime.frame(0.0);
            if by_button {
                click_element(&mut runtime, "filter-editor-apply");
            } else {
                command(&mut runtime, 'r');
            }
            (
                runtime.state.page_generation > before,
                runtime.state.browse.filters.clone(),
                runtime.state.filter_editor.validation.is_some(),
                runtime.state.filter_editor.applied.clone(),
            )
        };

        let empty_value = || filter_editor::FilterRowDraft {
            enabled: true,
            column: "event".into(),
            operator: filter_editor::FilterOperator::Equal,
            value: String::new(),
            second_value: String::new(),
        };
        let via_key = run("command-r-invalid-empty", Vec::new(), empty_value(), false);
        let via_button = run("apply-invalid-empty", Vec::new(), empty_value(), true);
        assert!(via_key.0, "Cmd+R on an empty filter row must still fetch");
        assert_eq!(via_key, via_button, "Apply button and Cmd+R must agree");
        assert!(via_key.1.is_empty(), "no filter is applied");
        assert!(via_key.2, "the empty row keeps its validation message");
        assert!(
            via_key.3.is_empty(),
            "the editor's applied snapshot is unchanged"
        );

        let applied = vec![TableFilterInput {
            column: "event".into(),
            operator: TableFilterOperator::Equal,
            value: Some("invoice.created".into()),
            second_value: None,
        }];
        let missing_second = || filter_editor::FilterRowDraft {
            enabled: true,
            column: "created_at".into(),
            operator: filter_editor::FilterOperator::Between,
            value: "2026-01-01".into(),
            second_value: String::new(),
        };
        let via_key = run(
            "command-r-invalid-second",
            applied.clone(),
            missing_second(),
            false,
        );
        let via_button = run(
            "apply-invalid-second",
            applied.clone(),
            missing_second(),
            true,
        );
        assert!(via_key.0, "Cmd+R on an invalid draft must still fetch");
        assert_eq!(via_key, via_button, "Apply button and Cmd+R must agree");
        assert_eq!(via_key.1, applied, "the last applied filters are retained");
        assert!(via_key.2, "the validation message stays visible");
        assert_eq!(
            via_key.3, applied,
            "the editor's applied snapshot is retained"
        );
    }

    pub(crate) fn isolated_test_engine(label: &str) -> Arc<ExplorerEngine> {
        let artifact_dir =
            std::env::temp_dir().join(format!("mydbms-rune-{}-{}", label, std::process::id()));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        ExplorerEngine::open(
            artifact_dir
                .join("state.sqlite")
                .to_string_lossy()
                .into_owned(),
        )
        .expect("isolated test engine")
    }

    #[test]
    fn saved_snippet_persists_name_and_sql_and_refreshes_state() {
        let mut state = State::default();
        state.engine = Some(isolated_test_engine("save-snippet"));
        let sql = "SELECT  'a' \nFROM t;  ";
        state
            .save_snippet(query_history::SnippetDraft {
                name: "Orders".into(),
                sql: sql.to_owned(),
            })
            .expect("snippet saved");
        assert_eq!(state.saved_snippets.len(), 1);
        assert_eq!(state.saved_snippets[0].name, "Orders");
        assert_eq!(state.saved_snippets[0].sql, sql);
        let persisted = state
            .engine
            .as_ref()
            .unwrap()
            .saved_snippets()
            .expect("read back");
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].sql, sql, "exact SQL bytes reach persistence");
    }

    #[test]
    fn shortcut_command_r_apply_filters_is_scoped_to_browse_route() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        assert!(state.table.is_some(), "SQL fixture retains the last table");
        state.engine = Some(isolated_test_engine("command-r-route"));
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        command(&mut runtime, 'r');
        assert_eq!(
            runtime.state.page_generation, before,
            "command-R outside Browse must not apply filters to a table that is not on screen"
        );

        runtime.update(|state, _| state.route = Route::Browse);
        command(&mut runtime, 'r');
        assert!(
            runtime.state.page_generation > before,
            "command-R in Browse still applies filters to the visible table"
        );
    }

    #[test]
    fn shortcut_command_r_is_ignored_while_a_modal_is_open() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-modal"));
        state.palette_open = true;
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        command(&mut runtime, 'r');
        assert_eq!(
            runtime.state.page_generation, before,
            "command-R must not apply filters underneath an open modal"
        );

        runtime.update(|state, _| state.palette_open = false);
        command(&mut runtime, 'r');
        assert!(runtime.state.page_generation > before);
    }

    #[test]
    fn shortcut_command_arrows_drive_next_and_previous_page() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-arrow-paging"));
        let mut tx = Tx::default();
        let cmd = rune::Mods {
            cmd: true,
            ..Default::default()
        };
        let before = state.page_generation;
        let right = rune::KeyEvent {
            key: rune::Key::Right,
            mods: cmd,
        };
        assert!(copy_shortcut(&mut state, &right, &mut tx));
        assert!(state.page_generation > before);
        assert_eq!(state.browse.offset, 25);

        let after_next = state.page_generation;
        let left = rune::KeyEvent {
            key: rune::Key::Left,
            mods: cmd,
        };
        assert!(copy_shortcut(&mut state, &left, &mut tx));
        assert!(state.page_generation > after_next);
        assert_eq!(state.browse.offset, 0);
    }

    #[test]
    fn shortcut_shift_command_e_dispatches_the_exact_count_request() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-shift-e"));
        let context = row_count_host::CountContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            table: "fixture_events".into(),
            session_id: tabs_host::active_session_id(&state),
        };
        let estimate = state
            .row_count
            .set_context(Some(context), vec![])
            .expect("first context starts an estimate");
        assert!(state.row_count.complete_worker(estimate.completion(Ok(
            row_count_host::CountValue {
                value: 1_234,
                is_exact: false,
            }
        ))));
        let stale = state
            .row_count
            .exact_request()
            .expect("an estimate offers an exact count");
        let stale_completion = stale.completion(Err(row_count_host::CountFailure));
        assert!(state
            .row_count
            .complete_worker(row_count_host::WorkerCompletion {
                token: stale_completion.token,
                key: stale_completion.key.clone(),
                action: stale_completion.action,
                result: Err(row_count_host::CountFailure),
            }));

        let event = rune::KeyEvent {
            key: rune::Key::Command('e'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        };
        assert!(exact_count_chord(&event));
        assert!(exact_count_chord(&rune::KeyEvent {
            key: rune::Key::Text("E".into()),
            mods: event.mods,
        }));
        let mut tx = Tx::default();
        assert!(copy_shortcut(&mut state, &event, &mut tx));
        assert!(
            !state.row_count.complete_worker(stale_completion),
            "the shortcut must consume the same request token as the count button"
        );
    }

    #[test]
    fn shortcut_shift_command_e_is_scoped_to_browse_and_outside_text_inputs() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-shift-e-guard"));
        let event = rune::KeyEvent {
            key: rune::Key::Command('e'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        };
        let mut tx = Tx::default();
        state.route = Route::Sql;
        assert!(!copy_shortcut(&mut state, &event, &mut tx));
        state.route = Route::Browse;
        state.palette_open = true;
        assert!(!copy_shortcut(&mut state, &event, &mut tx));
        state.palette_open = false;
        state.grid_find_text.focused = true;
        assert!(!copy_shortcut(&mut state, &event, &mut tx));
    }

    #[test]
    fn shortcut_shift_command_e_applies_while_typing_a_filter_value() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-shift-e-filter-focus"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        state.filter_editor.rows[0].value_edit.focused = true;
        let context = row_count_host::CountContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            table: "fixture_events".into(),
            session_id: tabs_host::active_session_id(&state),
        };
        let estimate = state
            .row_count
            .set_context(Some(context), vec![])
            .expect("first context starts an estimate");
        assert!(state.row_count.complete_worker(estimate.completion(Ok(
            row_count_host::CountValue {
                value: 1_234,
                is_exact: false,
            }
        ))));
        let stale = state
            .row_count
            .exact_request()
            .expect("an estimate offers an exact count");
        assert!(state
            .row_count
            .complete_worker(stale.completion(Err(row_count_host::CountFailure))));
        let sink = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));

        let event = rune::KeyEvent {
            key: rune::Key::Command('e'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        };
        let mut tx = Tx::default();
        assert!(copy_shortcut(&mut state, &event, &mut tx));
        assert!(
            state.row_count.is_resolving_exact_count(),
            "Cmd+Shift+E must dispatch while a filter value owns focus"
        );
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        drop(sink);
    }

    #[test]
    fn shortcut_shift_modifier_does_not_trigger_plain_command_chords() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("shift-chord-guard"));
        let mut tx = Tx::default();
        let shifted = |key: char| rune::KeyEvent {
            key: rune::Key::Command(key),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        };
        let plain = |key: char| rune::KeyEvent {
            key: rune::Key::Command(key),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        };

        let before = state.page_generation;
        assert!(!copy_shortcut(&mut state, &shifted('r'), &mut tx));
        assert_eq!(state.page_generation, before);
        assert!(state.filter_editor.validation.is_none());
        assert!(copy_shortcut(&mut state, &plain('r'), &mut tx));
        assert!(state.page_generation > before);

        let count_before = state.tabs.as_ref().unwrap().tabs().len();
        let active_before = tabs_host::active_tab_id(&state);
        assert!(!copy_shortcut(&mut state, &shifted('t'), &mut tx));
        assert!(!copy_shortcut(&mut state, &shifted('w'), &mut tx));
        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), count_before);
        assert!(!copy_shortcut(&mut state, &shifted('1'), &mut tx));
        assert_eq!(tabs_host::active_tab_id(&state), active_before);

        // Shift-Cmd-F is the filter shortcut, not find: it never opens grid find.
        assert!(copy_shortcut(&mut state, &shifted('f'), &mut tx));
        assert!(!state.grid_find_visible);
        // Leave the filter field so Cmd-F belongs to the grid again.
        for row in &mut state.filter_editor.rows {
            row.value_edit.focused = false;
        }
        assert!(copy_shortcut(&mut state, &plain('f'), &mut tx));
        assert!(state.grid_find_visible);
    }

    #[test]
    fn inspector_arrows_ignore_a_stale_browse_inspector_on_other_routes() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        assert_eq!(state.inspector.as_ref().unwrap().row_index, 0);
        state.route = Route::Sql;
        let down = rune::KeyEvent {
            key: rune::Key::Down,
            mods: Default::default(),
        };
        let mut tx = Tx::default();
        assert!(!route_inspector_arrows(
            &mut state,
            &down,
            Some("browse-grid"),
            &mut tx
        ));
        assert_eq!(state.inspector.as_ref().unwrap().row_index, 0);

        state.route = Route::Browse;
        // An open panel no longer claims arrows from every surface: only the
        // panel itself and the grid do.
        for focused in [None, Some("table-search"), Some("context-tab-strip")] {
            assert!(!route_inspector_arrows(&mut state, &down, focused, &mut tx));
            assert_eq!(state.inspector.as_ref().unwrap().row_index, 0);
        }
        assert!(route_inspector_arrows(
            &mut state,
            &down,
            Some("browse-grid"),
            &mut tx
        ));
        assert_eq!(state.inspector.as_ref().unwrap().row_index, 1);
        assert!(route_inspector_arrows(
            &mut state,
            &down,
            Some("row-inspector-field-0"),
            &mut tx
        ));
        assert_eq!(state.inspector.as_ref().unwrap().row_index, 2);
    }

    #[test]
    fn shortcut_command_w_is_ignored_while_cell_editor_is_open() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.cell_editor = Some(cell_editor_view::CellEditorModel::new(
            None,
            cell_editor::CellValue::Text("draft".into()),
            false,
            true,
        ));
        let before = tabs_host::active_tab_id(&state);
        let count_before = state.tabs.as_ref().unwrap().tabs().len();
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        command(&mut runtime, 'w');

        assert_eq!(tabs_host::active_tab_id(&runtime.state), before);
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().tabs().len(),
            count_before
        );
    }

    #[test]
    fn cell_editor_cmd_f_focuses_find_and_cmd_c_copies_the_whole_value() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.cell_editor = Some(cell_editor_view::CellEditorModel::new(
            None,
            cell_editor::CellValue::Text("whole value".into()),
            false,
            true,
        ));
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);

        command(&mut runtime, 'f');
        let editor = runtime
            .state
            .cell_editor
            .as_ref()
            .expect("editor stays open");
        assert!(editor.find.focused, "Cmd+F focuses the editor's find field");
        assert!(!editor.editor.focused);

        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("whole value"),
            "Cmd+C with no selection copies the whole cell value"
        );
    }

    #[test]
    fn shortcut_command_shift_d_opens_diagnostics_for_command_key_form() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        let mut mods = KeyEvent {
            key: Key::Text("d".into()),
            mods: Default::default(),
        }
        .mods;
        mods.cmd = true;
        mods.shift = true;
        let count_before = runtime.state.tabs.as_ref().unwrap().tabs().len();

        runtime.key(KeyEvent {
            key: Key::Command('d'),
            mods,
        });
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.route, Route::Diagnostics);
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().tabs().len(),
            count_before
        );
    }

    #[test]
    fn escape_cancels_scratchpad_clear_confirmation_before_hiding_panel() {
        let mut state = State::default();
        state.scratchpad_open = true;
        state.scratchpad_ui.clear_confirmation_open = true;
        assert!(route_escape(&mut state, None));
        assert!(!state.scratchpad_ui.clear_confirmation_open);
        assert!(state.scratchpad_open);
        assert!(route_escape(&mut state, None));
        assert!(!state.scratchpad_open);
    }

    #[test]
    fn table_sidebar_list_focus_routes_escape_like_table_search() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.table_search.replace_text("invoice");
        assert!(route_escape(&mut state, Some("table-sidebar-list")));
        assert!(state.table_search.text.is_empty());
    }

    #[test]
    fn shortcut_command_f_focuses_find_on_browse_route() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        assert!(!state.grid_find_text.focused);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        command(&mut runtime, 'f');
        assert!(runtime.state.grid_find_text.focused);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.label.as_deref() == Some("Find on page") && e.focused));
    }

    #[test]
    fn shortcut_command_f_while_table_search_focused_does_not_steal_focus() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        click_element(&mut runtime, "table-search");
        assert!(runtime.state.table_search.focused);

        command(&mut runtime, 'f');

        assert!(runtime.state.table_search.focused);
        assert!(!runtime.state.grid_find_text.focused);
        assert!(!runtime.state.grid_find_visible);
    }

    #[test]
    fn mounted_command_l_focuses_table_search_and_selects_with_existing_path() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables.extend(["customers".into(), "orders".into()]);
        state.table_search.replace_text("");
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        runtime.key(KeyEvent {
            key: Key::Command('l'),
            mods: rune::Mods {
                cmd: true,
                logo: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.table_search.focused);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.focused && e.path.contains("/table-search/")));

        type_into(&mut runtime, "orders");
        assert_eq!(runtime.state.table_search.text, "orders");
        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.table.as_deref(), Some("orders"));
    }

    #[test]
    fn shortcut_command_r_while_filter_draft_focused_applies_the_draft_and_refreshes() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-filter-draft"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: "invoice.created".into(),
                second_value: String::new(),
            }],
        );
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        click_element(&mut runtime, "filter-value");
        assert!(filter_editor_focused(&runtime.state));

        command(&mut runtime, 'r');

        assert!(runtime.state.page_generation > before);
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(runtime.state.browse.filters[0].column, "event");
        assert_eq!(
            runtime.state.filter_editor.applied,
            runtime.state.browse.filters
        );
    }

    #[test]
    fn mounted_filter_focus_shortcut_lands_in_the_first_value() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[
                filter_editor::FilterRowDraft {
                    enabled: true,
                    column: "event".into(),
                    operator: filter_editor::FilterOperator::Contains,
                    value: "invoice".into(),
                    second_value: String::new(),
                },
                filter_editor::FilterRowDraft {
                    enabled: true,
                    column: "id".into(),
                    operator: filter_editor::FilterOperator::Contains,
                    value: "9".into(),
                    second_value: String::new(),
                },
            ],
        );
        let first = state.filter_editor.rows[0].id;
        let second = state.filter_editor.rows[1].id;
        state.filter_editor.selected_row = Some(second);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        runtime.key(KeyEvent {
            key: Key::Command('f'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                logo: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.filter_editor.selected_row, Some(first));
        assert!(runtime.state.filter_editor.rows[0].value_edit.focused);
        assert!(!runtime.state.filter_editor.rows[1].value_edit.focused);
    }

    #[test]
    fn mounted_command_r_from_table_search_matches_apply_filters_click() {
        for by_button in [true, false] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.engine = Some(isolated_test_engine("command-r-table-search"));
            state.browse.offset = 25;
            state.filter_editor.restore(
                &state.grid.column_metadata(),
                &[],
                &[filter_editor::FilterRowDraft {
                    enabled: true,
                    column: "event".into(),
                    operator: filter_editor::FilterOperator::Contains,
                    value: "invoice".into(),
                    second_value: String::new(),
                }],
            );
            let before = state.page_generation;
            let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
            runtime.on_key = Some(copy_shortcut);
            runtime.frame(0.0);
            click_element(&mut runtime, "table-search");
            type_into(&mut runtime, "orders");
            assert!(runtime.state.table_search.focused);

            if by_button {
                click_element(&mut runtime, "filter-editor-apply");
            } else {
                runtime.key(KeyEvent {
                    key: Key::Command('r'),
                    mods: rune::Mods {
                        cmd: true,
                        logo: true,
                        ..Default::default()
                    },
                });
                runtime.frame(1.0 / 60.0);
                assert!(runtime.state.table_search.focused);
            }

            assert_eq!(
                runtime.state.page_generation,
                before + 1,
                "button: {by_button}"
            );
            assert_eq!(runtime.state.browse.offset, 0);
            assert_eq!(runtime.state.browse.filters.len(), 1);
            assert_eq!(
                runtime.state.browse.filters[0].value.as_deref(),
                Some("invoice")
            );
            assert_eq!(
                runtime.state.filter_editor.applied,
                runtime.state.browse.filters
            );
            assert_eq!(runtime.state.table_search.text, "orders");
        }
    }

    #[test]
    fn mounted_command_r_applies_a_freshly_typed_filter_value_and_refetches() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("command-r-typed-value"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "event".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: String::new(),
                second_value: String::new(),
            }],
        );
        let before = state.page_generation;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);

        click_element(&mut runtime, "filter-value");
        assert!(
            filter_editor_focused(&runtime.state),
            "value field is focused"
        );
        let focus = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .map(|element| (element.key, element.path));
        assert!(
            focus
                .as_ref()
                .is_some_and(|(key, path)| key.as_deref() == Some("filter-value")
                    || path.contains("filter-value")),
            "unexpected mounted focus: {focus:?}"
        );

        type_into(&mut runtime, "paid");
        assert_eq!(
            runtime.state.filter_editor.rows[0].displayed_value(),
            "paid"
        );

        runtime.key(KeyEvent {
            key: Key::Command('r'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);

        assert!(
            runtime.state.page_generation > before,
            "Cmd+R must request a refetch; status={:?}",
            runtime.state.status
        );
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some("paid")
        );
        assert_eq!(runtime.state.status, filter_host::FILTER_APPLIED_STATUS);
    }

    #[test]
    fn mounted_json_contains_filter_keeps_typed_value_and_requests_a_page() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("json-contains-exact-value"));
        state.filter_editor.restore(
            &state.grid.column_metadata(),
            &[],
            &[filter_editor::FilterRowDraft {
                enabled: true,
                column: "payload".into(),
                operator: filter_editor::FilterOperator::Equal,
                value: String::new(),
                second_value: String::new(),
            }],
        );
        let before = state.page_generation;
        // The real app always has an active handle; install one so Apply
        // actually dispatches a page request to the worker.
        let sink = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));
        let mut runtime = Runtime::new(state, view, (1000.0, 720.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let id = runtime.state.filter_editor.rows[0].id;

        click_element(&mut runtime, &format!("filter-operator-{id}-trigger"));
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.text.as_deref() == Some("Contains"))
            .expect("plain Contains option is offered on a JSON column")
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.filter_editor.rows[0].operator,
            filter_editor::FilterOperator::Contains
        );

        click_element(&mut runtime, "filter-value");
        let typed = "  key: \"value\"  ";
        type_into(&mut runtime, typed);
        assert_eq!(runtime.state.filter_editor.rows[0].displayed_value(), typed);

        click_element(&mut runtime, "filter-editor-apply");
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(
            runtime.state.browse.filters[0].operator,
            my_dbms_ffi::TableFilterOperator::Contains
        );
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some(typed),
            "applied filter value is byte-identical to what was typed"
        );
        assert!(
            runtime.state.page_generation > before,
            "Apply dispatched a page request"
        );
        let key = tabs_host::contextual_ui_key(
            &runtime.state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let dispatched = runtime.state.ui_sessions.get(&key);
        assert_eq!(dispatched.filters.len(), 1);
        assert_eq!(
            dispatched.filters[0].value.as_deref(),
            Some(typed),
            "the page request carries the exact typed value"
        );

        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        drop(sink);
    }

    #[test]
    fn shortcut_command_digits_select_nth_tab_and_ignore_nine() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        for n in 0..3 {
            let id = format!("extra-tab-{n}");
            let session = format!("extra-session-{n}");
            let _ = state
                .tabs
                .as_mut()
                .unwrap()
                .add_blank(|| (id.clone(), session.clone()));
        }
        let third_id = state.tabs.as_ref().unwrap().tabs()[2].id.clone();
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        command(&mut runtime, '3');
        assert_eq!(tabs_host::active_tab_id(&runtime.state), third_id);
        let active_before_nine = tabs_host::active_tab_id(&runtime.state);
        command(&mut runtime, '9');
        assert_eq!(tabs_host::active_tab_id(&runtime.state), active_before_nine);
    }

    #[test]
    fn mounted_row_delete_confirmation_dismisses_on_escape_without_dispatching() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.row_delete_confirmation = Some(row_delete_host::Confirmation {
            operation_id: 1,
            sql: vec!["DELETE FROM `t` WHERE `id` = 1001".into()],
            input: my_dbms_ffi::RowDeleteInput { rows: Vec::new() },
            context: row_delete_host::DeleteContext {
                route: Route::Browse,
                tab_id: "tab".into(),
                session_id: "session".into(),
                profile_id: state.profile.clone().unwrap_or_default(),
                database: state.database.clone().unwrap_or_default(),
                table: state.table.clone().unwrap_or_default(),
                table_key: state.grid_key.clone().unwrap_or_default(),
                generation: state.page_generation,
                row_identities: vec!["identity".into()],
            },
            row_count: 1,
        });
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("row-delete-modal-content")));

        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.row_delete_confirmation.is_none());
        assert!(runtime.state.row_delete_preview.is_none());
        assert!(runtime.state.row_delete_pending_delete.is_none());
    }

    #[test]
    fn mounted_palette_opens_types_selects_reports_unavailable_and_dismisses() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        command(&mut runtime, 'k');
        assert!(runtime.state.palette_open);
        assert!(runtime
            .elements()
            .iter()
            .any(
                |element| element.label.as_deref() == Some("Search command palette")
                    && element.focused
            ));
        runtime.key(KeyEvent {
            key: Key::Down,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.palette_ui.highlight.index, 1);
        runtime.key(KeyEvent {
            key: Key::Up,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.palette_ui.highlight.index, 0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("command-palette-card")));
        type_into(&mut runtime, ">New tab");
        assert!(
            runtime
                .state
                .palette_results
                .items
                .iter()
                .any(|item| item.title == "New tab"),
            "query={:?} layer={:?} results={:?}",
            runtime.state.palette_ui.query.text,
            runtime.state.palette_layer,
            runtime
                .state
                .palette_results
                .items
                .iter()
                .map(|item| item.title.as_str())
                .collect::<Vec<_>>()
        );
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(0.2);
        assert_eq!(runtime.state.tabs.as_ref().unwrap().tabs().len(), 2);
        assert_ne!(runtime.state.tabs.as_ref().unwrap().active_index(), 0);
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(0.3);
        assert!(!runtime.state.palette_open);
    }

    #[test]
    fn mounted_full_table_export_keeps_browse_and_renders_menu_and_progress_at_target_sizes() {
        use rune::tooling::{headless, Args};

        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            for (state_factory, suffix, progress, cancelled) in [
                (
                    complete_export_menu_state as fn() -> State,
                    "menu",
                    false,
                    false,
                ),
                (
                    complete_export_progress_state as fn() -> State,
                    "progress",
                    true,
                    false,
                ),
                (
                    complete_export_cancelled_state as fn() -> State,
                    "cancel",
                    false,
                    true,
                ),
            ] {
                let mut runtime = Runtime::new(
                    state_factory(),
                    view,
                    (width as f32, height as f32),
                    Env::new(true, 1.0),
                );
                runtime.frame(0.0);
                let elements = runtime.elements();
                let rect = |key: &str| {
                    elements
                        .iter()
                        .find(|element| element.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("missing {key} at {width}×{height}"))
                        .rect
                };
                let grid = rect("browse-grid");
                let panel = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("complete-table-export-modal"))
                    .map(|element| element.rect);
                assert!(grid[2] > 150.0, "browse grid lost width: {grid:?}");
                assert!(grid[3] > 100.0, "browse grid lost height: {grid:?}");
                if cancelled {
                    assert!(
                        panel.is_none(),
                        "cancel should close export panel: {panel:?}"
                    );
                } else {
                    let panel = panel.expect("export panel is mounted");
                    assert!(panel[2] <= 430.0 && panel[2] > 300.0);
                }
                assert!(runtime.state.has_page);
                assert_eq!(runtime.state.grid.row_count(), 12);
                if progress {
                    assert!(elements.iter().any(|element| {
                        element
                            .text
                            .as_deref()
                            .is_some_and(|text| text.contains("200 rows · 0 pages"))
                    }));
                } else {
                    if cancelled {
                        assert!(!elements.iter().any(|element| {
                            element.key.as_deref() == Some("complete-export-format-csv")
                        }));
                    } else {
                        assert!(elements.iter().any(|element| {
                            element.key.as_deref() == Some("complete-export-format-csv")
                        }));
                    }
                }

                let artifact_dir = std::env::temp_dir().join("mydbms-rune-complete-export");
                std::fs::create_dir_all(&artifact_dir).unwrap();
                let tree = elements
                    .iter()
                    .filter(|element| {
                        element.key.as_deref().is_some_and(|key| {
                            key.starts_with("complete-table-export")
                                || key.starts_with("complete-export")
                                || key == "browse-grid"
                                || key == "browse-grid-inspector"
                        })
                    })
                    .map(|element| {
                        format!("{:?} {:?} {:?}", element.key, element.text, element.rect)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                std::fs::write(
                    artifact_dir.join(format!("tree-{suffix}-{width}x{height}.txt")),
                    tree,
                )
                .unwrap();

                let path = artifact_dir.join(format!("{suffix}-{width}x{height}.png"));
                let spec = AppSpec::new(
                    "MyDBMS Rune full table export",
                    (width as f32, height as f32),
                    state_factory,
                    view,
                );
                let args = Args::parse_from(vec![
                    "rune".into(),
                    "--scale".into(),
                    "1".into(),
                    "--snap".into(),
                    path.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0".into(),
                ]);
                headless(App::new(spec).windowless(), args);
                let png = std::fs::read(path).expect("synthetic full-table export PNG");
                assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
                assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
                assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            }
        }
    }

    #[test]
    fn background_export_shows_shell_progress_instead_of_the_modal() {
        for (width, height) in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut runtime = Runtime::new(
                complete_export_background_state(),
                view,
                (width, height),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(elements.iter().any(|element| {
                element.key.as_deref() == Some("complete-export-background-indicator")
            }));
            assert!(!elements.iter().any(|element| {
                element.key.as_deref() == Some("complete-table-export-modal")
                    || element.key.as_deref() == Some("complete-table-export-modal-layer")
            }));
            for key in [
                "complete-export-show-progress",
                "complete-export-background-cancel",
            ] {
                assert!(
                    elements
                        .iter()
                        .any(|element| element.key.as_deref() == Some(key)),
                    "missing {key} at {width}×{height}"
                );
            }
            let label = elements
                .iter()
                .find(|element| {
                    element.text.as_deref().is_some_and(|text| {
                        text.starts_with("Exporting fixture_events · 200 rows · ")
                    })
                })
                .expect("background progress label");
            let elapsed = label
                .text
                .as_deref()
                .unwrap()
                .rsplit('·')
                .next()
                .unwrap()
                .trim();
            assert!(elapsed.contains(':'), "elapsed clock missing: {elapsed:?}");
        }
    }

    #[test]
    fn show_progress_from_the_shell_reopens_the_export_modal() {
        let mut runtime = Runtime::new(
            complete_export_background_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        click_element(&mut runtime, "complete-export-show-progress");
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.state.complete_table_export_ui.background);
        runtime.frame(1.0 / 60.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|element| element.key.as_deref() == Some("complete-table-export-modal")));
        assert!(!elements.iter().any(|element| {
            !element.exiting
                && element.key.as_deref() == Some("complete-export-background-indicator")
        }));
    }

    #[test]
    fn cancel_from_the_shell_indicator_stops_the_background_export() {
        let mut runtime = Runtime::new(
            complete_export_background_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        click_element(&mut runtime, "complete-export-background-cancel");
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.state.complete_table_export_ui.open);
        assert!(!runtime.state.complete_table_export_ui.background);
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Idle
        );
        assert!(!runtime.elements().iter().any(|element| {
            !element.exiting
                && element.key.as_deref() == Some("complete-export-background-indicator")
        }));
    }

    #[test]
    fn palette_export_action_opens_mounted_flow_without_refetching_browse() {
        use command_palette::{Action, Item};
        use command_palette_view::CommandPaletteHost;

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let page_generation = state.page_generation;
        let row_count = state.grid.row_count();
        state.palette_open = true;
        state.palette_select(Item::action(Action::ExportTable), false, &mut Tx::default());

        assert!(!state.palette_open);
        assert!(state.complete_table_export_ui.open);
        assert!(state.has_page);
        assert_eq!(state.page_generation, page_generation);
        assert_eq!(state.grid.row_count(), row_count);
        assert_eq!(state.grid.selected_row_indices(), [1]);
    }

    #[test]
    fn mounted_export_scripts_native_save_dialog_and_large_table_confirmation() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let page_generation = state.page_generation;
        let row_count = state.grid.row_count();
        state.complete_table_export_ui.test_preflight_estimate = Some(Some(15_001));

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-full-table-open");
        click_element(&mut runtime, "complete-export-format-csv");
        let (kind, options) = runtime
            .file_dialog()
            .expect("mounted full-table export requests a native save dialog");
        assert_eq!(kind, rune::FileDialogKind::Save);
        assert_eq!(options.title, "Export full table");
        assert_eq!(options.file_name.as_deref(), Some("fixture_events.csv"));

        runtime
            .resolve_file_dialog(Some(std::path::PathBuf::from(
                "/tmp/synthetic-fixture-events.csv",
            )))
            .unwrap();
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::AwaitingLargeTableConfirmation { estimate: 15_001 }
        );
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.row_count(), row_count);
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);

        click_element(&mut runtime, "complete-export-dismiss");
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Idle
        );
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);
        assert_eq!(runtime.state.page_generation, page_generation);
    }

    #[test]
    fn mounted_export_rejects_a_late_save_dialog_result_after_same_table_tab_switch() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        complete_table_export_dispatch::open(&mut state);
        state.complete_table_export_ui.test_preflight_estimate = Some(Some(15_001));

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        click_element(&mut runtime, "complete-export-format-csv");
        assert!(runtime.file_dialog().is_some());
        let source_tab = complete_table_export_dispatch::active_tab_id(&runtime.state).unwrap();
        tabs_host::duplicate(&mut runtime.state);
        assert_ne!(
            complete_table_export_dispatch::active_tab_id(&runtime.state).as_deref(),
            Some(source_tab.as_str())
        );
        let generation_after_switch = runtime.state.page_generation;

        runtime
            .resolve_file_dialog(Some(std::path::PathBuf::from(
                "/tmp/stale-synthetic-fixture-events.csv",
            )))
            .unwrap();
        runtime.frame(1.0 / 60.0);
        assert!(!runtime.state.complete_table_export_ui.open);
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Idle
        );
        assert_eq!(runtime.state.page_generation, generation_after_switch);
    }

    #[test]
    fn mounted_export_progress_and_cancel_use_tab_fenced_dispatch() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        complete_table_export_dispatch::open(&mut state);
        let tab_id = complete_table_export_dispatch::active_tab_id(&state).unwrap();
        let dialog = state.complete_table_export.request().unwrap();
        let (token, _) = state
            .complete_table_export
            .destination_selected(dialog, std::path::PathBuf::from("/tmp/synthetic.csv"))
            .unwrap();
        let request = state.complete_table_export.prepare_worker(token).unwrap();
        let page_generation = state.page_generation;

        complete_table_export_dispatch::apply_progress(
            &mut state,
            &tab_id,
            token,
            complete_table_export::ExportProgress {
                rows: 200,
                ..Default::default()
            },
        );
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime.elements().iter().any(|element| {
            element
                .text
                .as_deref()
                .is_some_and(|text| text.contains("200 rows · 0 pages"))
        }));
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);

        click_element(&mut runtime, "complete-export-cancel");
        assert!(request.cancelled.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Idle
        );
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);
    }

    #[test]
    fn mounted_export_receives_async_fake_page_source_progress_and_completion() {
        use crate::complete_table_export::{
            CompleteTableColumn, CompleteTablePage, ExportPageRequest,
        };
        use my_dbms_ffi::ColumnKind;
        use std::sync::mpsc;

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        complete_table_export_dispatch::open(&mut state);
        let tab_id = complete_table_export_dispatch::active_tab_id(&state).unwrap();
        let dialog = state.complete_table_export.request().unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let destination = std::env::temp_dir().join(format!(
            "mydbms-rune-mounted-export-{}-{unique}.csv",
            std::process::id()
        ));
        let (token, path) = state
            .complete_table_export
            .destination_selected(dialog, destination.clone())
            .unwrap();
        let request = state.complete_table_export.prepare_worker(token).unwrap();
        let page_generation = state.page_generation;
        let (progress_tx, progress_rx) = mpsc::channel();
        let worker_table = request.context.table.clone();
        let worker_format = request.format;
        let cancelled = request.cancelled.clone();
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));

        let worker = std::thread::spawn(move || {
            let mut loader = |_page: &ExportPageRequest| {
                Ok(CompleteTablePage {
                    table: "fixture_events".into(),
                    columns: vec![CompleteTableColumn {
                        name: "event".into(),
                        data_type: "varchar".into(),
                        nullable: false,
                        kind: ColumnKind::Text,
                        is_primary_key: false,
                    }],
                    rows: vec![vec![Some("synthetic-event".into())]],
                    truncated: vec![vec![false]],
                    has_more: false,
                    next_primary_key: None,
                })
            };
            complete_table_export_host::run_export_with_loader(
                &worker_table,
                worker_format,
                &path,
                &cancelled,
                &mut loader,
                &mut |rows| {
                    progress_tx.send(rows).unwrap();
                },
            )
        });

        let rows = progress_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("background fake source reports progress asynchronously");
        complete_table_export_dispatch::apply_progress(&mut runtime.state, &tab_id, token, rows);
        runtime.frame(0.0);
        assert!(runtime.elements().iter().any(|element| {
            element
                .text
                .as_deref()
                .is_some_and(|text| text.contains("1 rows · 1 pages"))
        }));
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);

        let result = worker.join().unwrap();
        complete_table_export_dispatch::apply_finish(&mut runtime.state, &tab_id, token, result);
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.complete_table_export.phase(),
            &complete_table_export_host::Phase::Complete { rows: 1 }
        );
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.selected_row_indices(), [1]);
        assert_eq!(
            std::fs::read_to_string(&destination).unwrap(),
            "event\r\nsynthetic-event\r\n"
        );
        std::fs::remove_file(destination).unwrap();
    }

    #[test]
    fn mounted_tabs_retain_sql_filters_and_selection_per_context() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.filter_editor_key = None;
        state.route = Route::Sql;
        state.query_model.editor.text = "SELECT first_context".into();
        state.browse.filters = vec![TableFilterInput {
            column: "state".into(),
            operator: TableFilterOperator::Contains,
            value: Some("complete".into()),
            second_value: None,
        }];
        state.browse.filter_draft = vec![filter_editor::FilterRowDraft {
            enabled: true,
            column: "event".into(),
            operator: filter_editor::FilterOperator::Contains,
            value: "invoice".into(),
            second_value: String::new(),
        }];
        let selected_row = state.grid.row_identity_at(3).unwrap().to_owned();
        state.grid.table_state_mut().select(selected_row.clone());
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        tabs_host::add(&mut runtime.state);
        runtime.frame(0.1);
        assert_eq!(runtime.state.tabs.as_ref().unwrap().tabs().len(), 2);
        runtime.state.tabs.as_mut().unwrap().active_mut().identity = tabs::TabIdentity {
            profile_id: Some("fixture-profile".into()),
            database: Some("fixture_database".into()),
            table: Some("fixture_events".into()),
        };
        runtime.state.profile = Some("fixture-profile".into());
        runtime.state.database = Some("fixture_database".into());
        runtime.state.table = Some("fixture_events".into());
        runtime.state.grid_key = None;
        runtime.state.route = Route::Sql;
        runtime.state.query_model.editor.text = "SELECT second_context".into();
        runtime.state.browse.filters = vec![TableFilterInput {
            column: "state".into(),
            operator: TableFilterOperator::Equal,
            value: Some("failed".into()),
            second_value: None,
        }];

        click_element(&mut runtime, "context-tab-rune-tab-1");
        assert_eq!(runtime.state.route, Route::Sql);
        assert_eq!(
            runtime.state.query_model.editor.text,
            "SELECT first_context"
        );
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some("complete")
        );
        assert_eq!(runtime.state.browse.filter_draft[0].value, "invoice");
        assert_eq!(
            runtime.state.browse.selected_row.as_deref(),
            Some(selected_row.as_str())
        );

        click_element(&mut runtime, "context-tab-rune-tab-2");
        assert_eq!(
            runtime.state.query_model.editor.text,
            "SELECT second_context"
        );
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some("failed")
        );
    }

    #[test]
    fn middle_click_closes_the_pressed_tab_and_keeps_the_other() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        tabs_host::add(&mut runtime.state);
        runtime.frame(0.1);
        let ids: Vec<String> = runtime
            .state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        assert_eq!(ids.len(), 2);
        let target = runtime
            .elements()
            .into_iter()
            .find(|element| {
                element.key.as_deref() == Some(format!("context-tab-{}", ids[1]).as_str())
            })
            .unwrap_or_else(|| {
                let keys: Vec<String> = runtime
                    .elements()
                    .into_iter()
                    .filter_map(|element| element.key)
                    .filter(|key| key.starts_with("context-tab"))
                    .collect();
                panic!("second tab mounted; keys: {keys:?}")
            })
            .rect;
        let (x, y) = (target[0] + target[2] / 2.0, target[1] + target[3] / 2.0);
        runtime.button_down(x, y, rune::PointerButton::Middle);
        runtime.button_up(x, y, rune::PointerButton::Middle);
        runtime.frame(0.2);
        let remaining: Vec<String> = runtime
            .state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .map(|tab| tab.id.clone())
            .collect();
        assert_eq!(remaining, vec![ids[0].clone()]);
        assert!(runtime.elements().iter().any(|element| {
            element.key.as_deref() == Some(format!("context-tab-{}", ids[0]).as_str())
        }));
    }

    #[test]
    fn mounted_tabs_retain_independent_sql_results_selection_find_width_and_status() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        state.query_model.editor.set_caret(7);
        let first_column = state.query_grid.column_identity_at(0).unwrap().to_owned();
        let first_row = state.query_grid.row_identity_at(0).unwrap().to_owned();
        state.query_grid.table_state_mut().select(first_row);
        state
            .query_grid
            .table_state_mut()
            .set_column_width(first_column.clone(), 240.0);
        state.query_grid.set_find_query("synthetic".into());
        state.query_model.message = "First tab result status".into();
        state.query_model.result_rows = 1;
        state.query_model.row_limit = 25;

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        tabs_host::add(&mut runtime.state);
        runtime.state.route = Route::Sql;
        runtime.state.query_model.editor.text = "SELECT second_tab".into();
        runtime.state.query_model.editor.set_caret(9);
        runtime.state.query_model.message = "Second tab result status".into();
        runtime.state.query_model.result_rows = 1;
        runtime.state.query_model.row_limit = 50;
        let page = no_primary_key_page("second-result");
        runtime.state.query_prepared = grid::prepare_page("query:second-tab", &page, None).ok();
        runtime.state.install_query_page(page);
        let second_column = runtime
            .state
            .query_grid
            .column_identity_at(0)
            .unwrap()
            .to_owned();
        let second_row = runtime
            .state
            .query_grid
            .row_identity_at(0)
            .unwrap()
            .to_owned();
        runtime
            .state
            .query_grid
            .table_state_mut()
            .select(second_row);
        runtime
            .state
            .query_grid
            .table_state_mut()
            .set_column_width(second_column.clone(), 300.0);
        runtime.state.query_grid.set_find_query("second".into());

        click_element(&mut runtime, "context-tab-rune-tab-1");
        assert_eq!(
            runtime.state.query_model.editor.text,
            "SELECT id, email FROM customers WHERE id = 42;"
        );
        assert_eq!(
            query::query_view::caret_utf16(&runtime.state.query_model.editor),
            7
        );
        assert_eq!(runtime.state.query_model.message, "First tab result status");
        assert_eq!(runtime.state.query_model.row_limit, 25);
        assert_eq!(runtime.state.query_grid.find_query(), "synthetic");
        assert_eq!(
            runtime
                .state
                .query_grid
                .table_state()
                .column_width(&first_column),
            Some(240.0)
        );
        assert_eq!(
            runtime.state.query_grid.selected_rows_csv().unwrap(),
            "email\r\nsynthetic@example.test\r\n"
        );

        click_element(&mut runtime, "context-tab-rune-tab-2");
        assert_eq!(runtime.state.query_model.editor.text, "SELECT second_tab");
        assert_eq!(
            query::query_view::caret_utf16(&runtime.state.query_model.editor),
            9
        );
        assert_eq!(
            runtime.state.query_model.message,
            "Second tab result status"
        );
        assert_eq!(runtime.state.query_model.row_limit, 50);
        assert_eq!(runtime.state.query_grid.find_query(), "second");
        assert_eq!(
            runtime
                .state
                .query_grid
                .table_state()
                .column_width(&second_column),
            Some(300.0)
        );
        assert_eq!(
            runtime.state.query_grid.selected_rows_csv().unwrap(),
            "value\r\nsecond-result\r\n"
        );
    }

    #[test]
    fn mounted_sql_tabs_and_results_render_at_reference_window_sizes() {
        use rune::tooling::{headless, Args};

        let state_factory = || {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            tabs_host::initialize(&mut state, None);
            tabs_host::add(&mut state);
            state.route = Route::Sql;
            state.query_model.editor.text = "SELECT mounted_result".into();
            let page = no_primary_key_page("mounted-result");
            state.query_prepared = grid::prepare_page("query:mounted", &page, None).ok();
            state.install_query_page(page);
            state
        };

        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut runtime = Runtime::new(
                state_factory(),
                view,
                (width as f32, height as f32),
                Env::new(false, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-tab-rune-tab-1")));
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("context-tab-rune-tab-2")));
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("sql-results")));
            let console_bottom = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("query-console"))
                .unwrap()
                .rect[1]
                + elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("query-console"))
                    .unwrap()
                    .rect[3];
            let splitter_top = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("sql-results-splitter"))
                .unwrap()
                .rect[1];
            assert!(
                console_bottom <= splitter_top,
                "SQL editor overlaps results"
            );

            let artifact_dir = std::env::temp_dir().join("mydbms-rune-query-tabs");
            std::fs::create_dir_all(&artifact_dir).unwrap();
            let tree = elements
                .iter()
                .filter(|element| {
                    element.key.as_deref().is_some_and(|key| {
                        key.starts_with("context-tab-")
                            || key.starts_with("sql-")
                            || key.starts_with("query-")
                    })
                })
                .map(|element| format!("{:?} {:?} {:?}", element.key, element.text, element.rect))
                .collect::<Vec<_>>()
                .join("\n");
            std::fs::write(
                artifact_dir.join(format!("tree-{width}x{height}.txt")),
                tree,
            )
            .unwrap();

            let path = artifact_dir.join(format!("query-tabs-{width}x{height}.png"));
            let spec = AppSpec::new(
                "MyDBMS Rune SQL tabs",
                (width as f32, height as f32),
                state_factory,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            let png = std::fs::read(path).expect("mounted SQL tabs PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }

    #[test]
    fn mounted_tab_host_duplicates_closes_caps_and_rejects_old_tab_results() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.filters = vec![TableFilterInput {
            column: "state".into(),
            operator: TableFilterOperator::Contains,
            value: Some("complete".into()),
            second_value: None,
        }];
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let original_id = runtime.state.tabs.as_ref().unwrap().active().id.clone();
        runtime.state.query_model.editor.text = "SELECT original_tab".into();
        let original_page = no_primary_key_page("original-result");
        runtime.state.query_prepared =
            grid::prepare_page("query:original-tab", &original_page, None).ok();
        runtime.state.install_query_page(original_page);

        let source_sql = runtime.state.query_model.editor.text.clone();
        tabs_host::duplicate(&mut runtime.state);
        let duplicate = runtime.state.tabs.as_ref().unwrap().active();
        assert_ne!(duplicate.id, original_id);
        assert_ne!(duplicate.session_id, "rune-tab-session-1");
        assert_eq!(duplicate.identity.table.as_deref(), Some("fixture_events"));
        assert!(duplicate.initial_request.is_none());
        assert_eq!(runtime.state.route, Route::Browse);
        assert_eq!(
            runtime.state.query_model.editor.text, source_sql,
            "⌘D deep-copies the source tab's SQL draft"
        );
        assert_eq!(runtime.state.query_grid.row_count(), 0);
        assert_eq!(runtime.state.browse.offset, 0);
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some("complete")
        );

        let stale_id = duplicate.id.clone();
        let stale_session = duplicate.session_id.clone();
        tabs_host::close(&mut runtime.state, &stale_id, &mut Tx::default());
        if runtime.state.pending_tab_close.is_some() {
            tabs_host::confirm_close(&mut runtime.state, &mut Tx::default());
        }
        assert_eq!(runtime.state.tabs.as_ref().unwrap().tabs().len(), 1);
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().active().id,
            original_id
        );
        assert!(!runtime.state.query_tab_runtime.contains_key(&stale_id));
        assert_eq!(runtime.state.query_model.editor.text, "SELECT original_tab");
        assert_eq!(runtime.state.query_grid.row_count(), 1);
        assert_eq!(
            runtime.state.query_grid.selected_rows_csv(),
            Err(grid::ExportError::EmptySelection)
        );
        assert!(!page_completion_is_current(
            &runtime.state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            &stale_id,
            &stale_session,
            runtime.state.page_generation,
        ));

        for _ in 1..tabs::MAX_TABS {
            tabs_host::add(&mut runtime.state);
        }
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().tabs().len(),
            tabs::MAX_TABS
        );
        tabs_host::add(&mut runtime.state);
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().tabs().len(),
            tabs::MAX_TABS
        );
    }

    #[test]
    fn mounted_palette_card_fits_narrow_and_wide_rune_layouts() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            navigation_host::show_palette(&mut state);
            let mut runtime = Runtime::new(state, view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let card = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("command-palette-card"))
                .expect("mounted palette card");
            assert!(card.rect[0] >= 0.0 && card.rect[1] >= 0.0);
            assert!(card.rect[0] + card.rect[2] <= size.0 + 1.0);
            assert!(card.rect[1] + card.rect[3] <= size.1 + 1.0);
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("browse-grid")));
        }
    }

    #[test]
    fn mounted_palette_uses_cached_profile_database_and_table_candidates() {
        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        command(&mut runtime, 'k');
        type_into(&mut runtime, "Fixture connection");
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert_eq!(
            runtime.state.palette_layer,
            command_palette::Layer::BrowseDatabases {
                profile_id: "fixture-profile".into()
            }
        );
        assert!(runtime
            .state
            .palette_results
            .items
            .iter()
            .any(|item| item.title == "fixture_database"));
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert!(runtime
            .state
            .palette_results
            .items
            .iter()
            .any(|item| item.title == "fixture_events"));
        let page_generation = runtime.state.page_generation;
        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(0.1);
        assert!(!runtime.state.palette_open);
        assert_eq!(runtime.state.page_generation, page_generation);
        assert!(runtime.state.has_page);
        assert_eq!(runtime.state.grid.find_query(), "invoice");
    }

    #[test]
    fn mounted_scratchpad_panel_fits_narrow_and_wide_rune_layouts() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_null_scratchpad_scene(&mut state);
            state.scratchpad_open = true;
            let mut runtime = Runtime::new(state, view, size, Env::new(true, 1.0));
            runtime.frame(0.0);
            let elements = runtime.elements();
            let panel = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("scratchpad-panel"))
                .expect("mounted scratchpad panel");
            assert!(panel.rect[0] >= 0.0 && panel.rect[1] >= 0.0);
            assert!(panel.rect[0] + panel.rect[2] <= size.0 + 1.0);
            assert!(panel.rect[1] + panel.rect[3] <= size.1 + 1.0);
            assert!(
                (size.0 - 16.0 - (panel.rect[0] + panel.rect[2])).abs() <= 2.0,
                "scratchpad must float 16pt from the trailing edge: {:?}",
                panel.rect
            );
            assert!(
                (size.1 - 16.0 - (panel.rect[1] + panel.rect[3])).abs() <= 2.0,
                "scratchpad must float 16pt from the bottom edge: {:?}",
                panel.rect
            );
            assert!(
                panel.rect[3] < size.1 - 80.0,
                "scratchpad height must be intrinsic, not full-height: {:?}",
                panel.rect
            );
            assert!(panel.rect[2] <= 341.0, "scratchpad width stays 340pt");
            assert!(elements
                .iter()
                .any(|element| element.key.as_deref() == Some("browse-grid")));
        }
    }

    #[test]
    fn mounted_scratchpad_captures_raw_null_copies_removes_and_returns_in_filtered_lens() {
        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        hover_click_element(&mut runtime, "row-inspector-capture-2-2");
        assert_eq!(runtime.state.scratchpad.len(), 1);
        let entry = runtime.state.scratchpad.entries()[0].clone();
        assert!(entry.is_null_value);
        assert_eq!(entry.value, "");
        assert_eq!(entry.copy_value(), "NULL");
        assert_eq!(
            entry.provenance.primary_key_values,
            vec![
                scratchpad::ScratchpadPrimaryKeyValue {
                    column: "id".into(),
                    value: "3".into(),
                },
                scratchpad::ScratchpadPrimaryKeyValue {
                    column: "event".into(),
                    value: "invoice.created".into(),
                },
            ]
        );
        assert_eq!(entry.table_name, "fixture_events");
        assert_eq!(entry.column_name, "note");
        let mut shortcut = KeyEvent {
            key: Key::Command('y'),
            mods: Default::default(),
        };
        shortcut.mods.cmd = true;
        shortcut.mods.shift = true;
        runtime.key(shortcut);
        runtime.frame(0.1);
        assert!(runtime.state.scratchpad_open);
        let entry_key = format!("scratchpad-entry-{:?}", entry.id);
        click_element(&mut runtime, &format!("scratchpad-copy-{:?}", entry.id));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("NULL")
        );
        click_element(&mut runtime, &entry_key);
        assert_eq!(runtime.state.grid.find_query(), "invoice");
        assert_eq!(runtime.state.grid.selected_row_indices(), vec![2]);
        click_element(&mut runtime, "scratchpad-copy-selected");
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("NULL")
        );
        let remove_key = format!("scratchpad-remove-{:?}", entry.id);
        click_element(&mut runtime, &remove_key);
        assert!(runtime.state.scratchpad.is_empty());
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("scratchpad-empty")));
        click_element(&mut runtime, "scratchpad-close");
        assert!(!runtime.state.scratchpad_open);
        click_element(&mut runtime, "toggle-scratchpad");
        assert!(runtime.state.scratchpad_open);
    }

    #[test]
    fn mounted_scratchpad_clear_requires_a_second_confirmation_action() {
        let mut state = State::default();
        fixture_scratchpad_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        assert_eq!(runtime.state.scratchpad.len(), 1);
        click_element(&mut runtime, "scratchpad-clear");
        assert_eq!(runtime.state.scratchpad.len(), 1);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("scratchpad-cancel-clear")));
        click_element(&mut runtime, "scratchpad-clear");
        assert!(runtime.state.scratchpad.is_empty());
    }

    #[test]
    fn palette_clear_filters_clears_retained_editor_drafts() {
        use command_palette_view::CommandPaletteHost;
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.filters = vec![my_dbms_ffi::TableFilterInput {
            column: "id".into(),
            operator: my_dbms_ffi::TableFilterOperator::Equal,
            value: Some("999".into()),
            second_value: None,
        }];
        state
            .filter_editor
            .install_applied(&state.grid.column_metadata(), &state.browse.filters);
        state.browse.offset = 50;
        state.palette_select(
            command_palette::Item::action(command_palette::Action::ClearFilters),
            false,
            &mut Tx::default(),
        );
        assert!(state.browse.filters.is_empty());
        assert_eq!(state.browse.offset, 0);
        assert!(state
            .filter_editor
            .prepare(&state.grid.column_metadata(), |_, value| value.to_owned())
            .unwrap()
            .is_empty());
        assert_eq!(state.browse.filter_draft, state.filter_editor.draft_rows());
    }

    #[test]
    fn mounted_scratchpad_uses_primary_key_filter_fallback_for_absent_retained_row() {
        let mut state = State::default();
        fixture_null_scratchpad_scene(&mut state);
        state.scratchpad.add(scratchpad::ScratchpadEntry::capture(
            "fixture_events",
            "note",
            Some("not on this page"),
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("999".into()), Some("missing".into()), None],
        ));
        state.scratchpad_open = true;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        let entry_id = runtime.state.scratchpad.entries()[0].id;
        let page_generation = runtime.state.page_generation;
        click_element(&mut runtime, &format!("scratchpad-entry-{entry_id:?}"));
        assert_eq!(runtime.state.page_generation, page_generation);
        assert!(runtime.state.has_page);
        assert_eq!(runtime.state.browse.filters.len(), 1);
        assert_eq!(runtime.state.browse.filters[0].column, "id");
        assert_eq!(
            runtime.state.browse.filters[0].value.as_deref(),
            Some("999")
        );
        let prepared = runtime
            .state
            .filter_editor
            .prepare(&runtime.state.grid.column_metadata(), |_, value| {
                value.to_owned()
            })
            .expect("scratchpad filters are editable");
        assert_eq!(prepared, runtime.state.browse.filters);
        assert_eq!(runtime.state.filter_value.text, "999");
        assert!(runtime.state.status.contains("filters ready"));
    }

    #[test]
    fn database_and_table_search_fields_retain_real_keyboard_input() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.databases = vec!["tenant_alpha".into(), "archive".into()];
        state.database = Some("tenant_alpha".into());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        click_element(&mut runtime, "database-select-trigger");
        click_element(&mut runtime, "database-search");
        type_into(&mut runtime, "tenant");
        assert_eq!(runtime.state.database_search.text, "tenant");
        let visible = runtime.elements();
        let options: Vec<_> = visible.iter().filter(|e| e.role == "option").collect();
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].label.as_deref(), Some("tenant_alpha"));

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables.push("users".into());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        click_element(&mut runtime, "table-search");
        type_into(&mut runtime, "users");
        assert_eq!(runtime.state.table_search.text, "users");
        let visible = runtime.elements();
        assert!(visible.iter().any(|e| e.key.as_deref() == Some("users")));
        assert!(!visible
            .iter()
            .any(|e| e.key.as_deref() == Some("fixture_events")));
        click_element(&mut runtime, "filter-value");
        type_into(&mut runtime, "invoice");
        assert_eq!(runtime.state.filter_value.text, "invoice");
    }

    #[test]
    fn browse_grid_find_input_filters_noncontiguous_rows_and_keeps_source_actions() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let source_row = state.grid.row_identity_at(1).unwrap().to_owned();
        state.inspector = grid::inspector::inspect_row(&state.grid, 0);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        click_element(&mut runtime, "browse-find-toggle");
        click_element(&mut runtime, "browse-grid-find");
        type_into(&mut runtime, "payment");
        assert_eq!(runtime.state.grid_find_text.text, "payment");
        assert_eq!(runtime.state.grid.find_count(), 8);
        assert_eq!(runtime.state.grid.visible_row_count(), 4);
        assert_eq!(
            runtime.state.grid.visible_row_identity_at(0),
            Some(source_row.as_str())
        );
        command(&mut runtime, 'c');
        assert!(
            runtime.state.error.is_none(),
            "Command-C in find must not copy grid rows"
        );
        let event_column = runtime.state.grid.column_identity_at(1).unwrap().to_owned();
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&event_column))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("first visible match has an event cell");
        let clicked_source_row = cell
            .path
            .split("/rows/")
            .nth(1)
            .and_then(|path| path.split('/').next())
            .expect("grid cell path includes its stable source row identity")
            .to_owned();
        let (x, y) = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        runtime.pointer_move(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        for _ in 0..12 {
            runtime.frame(1.0 / 120.0);
        }
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);
        let target = runtime
            .state
            .cell_editor
            .as_ref()
            .and_then(|editor| editor.target.as_ref())
            .unwrap();
        assert_eq!(target.target_column, "event");
        assert_eq!(target.row_identity, clicked_source_row);
        assert_eq!(
            runtime.state.cell_editor.as_ref().unwrap().editor.text,
            "payment.authorized"
        );
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        click_element(&mut runtime, "browse-find-next");
        assert_eq!(runtime.state.grid.selected_row_indices(), vec![1]);
        assert_eq!(runtime.state.grid.find_count_text(), "2 / 8");
        click_element(&mut runtime, "browse-find-previous");
        assert_eq!(runtime.state.grid.selected_row_indices(), vec![1]);
        assert_eq!(runtime.state.grid.find_count_text(), "1 / 8");
        click_element(&mut runtime, "browse-find-next");
        click_element(&mut runtime, "browse-find-next");
        assert_eq!(runtime.state.grid.selected_row_indices(), vec![4]);
        assert_eq!(runtime.state.grid.find_count_text(), "3 / 8");
        assert!(runtime
            .state
            .grid
            .selected_rows_csv()
            .unwrap()
            .contains("payment.captured"));
        click_element(&mut runtime, "browse-find-clear");
        assert_eq!(runtime.state.grid.visible_row_count(), 12);
        assert_eq!(runtime.state.grid.selected_row_indices(), vec![4]);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid")));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-grid-inspector")));
    }

    #[test]
    fn grid_copy_in_memory_mode_keeps_the_existing_plain_csv_bytes() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let row = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(row);
        let expected = state.grid.selected_rows_csv().unwrap();
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_element(&mut runtime, "browse-actions-trigger");
        click_menu(&mut runtime, "Copy rows");
        settle_worker(&mut runtime);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(expected.as_str()),
            "the plain-text clipboard form must stay byte-identical"
        );
    }

    #[test]
    fn local_sort_find_activation_and_copy_keep_the_source_row_mapping() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.sort = Some(TableSortInput {
            column: "created_at".into(),
            direction: TableSortDirection::Descending,
        });
        let server_sort = state.browse.sort.clone();
        let page_generation = state.page_generation;
        state.grid.set_local_sort_enabled(true);
        assert!(state.grid.apply_local_sort("event", SortDir::Ascending));
        state.browse.local_sort = Some(TableSortInput {
            column: "event".into(),
            direction: TableSortDirection::Ascending,
        });
        assert_eq!(state.browse.sort, server_sort);
        assert_eq!(state.page_generation, page_generation);
        let source_id = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(source_id.clone());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        click_element(&mut runtime, "browse-find-toggle");
        click_element(&mut runtime, "browse-grid-find");
        type_into(&mut runtime, "payment");
        assert_eq!(runtime.state.grid.visible_row_count(), 4);
        let sorted_sources = (0..4)
            .map(|visible| {
                runtime
                    .state
                    .grid
                    .visible_row_identity_at(visible)
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        let expected = [1usize, 4, 10, 7].map(|source| {
            runtime
                .state
                .grid
                .row_identity_at(source)
                .unwrap()
                .to_owned()
        });
        assert_eq!(sorted_sources, expected);

        let column = runtime.state.grid.column_identity_at(1).unwrap().to_owned();
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&column))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("the sorted find lens renders a payment event cell");
        assert!(
            cell.path.contains(&source_id),
            "first sorted match should retain its source identity: {}",
            cell.path
        );
        let (x, y) = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);
        for _ in 0..2 {
            runtime.pointer_move(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_down(x, y);
            runtime.frame(1.0 / 120.0);
            runtime.pointer_up(x, y);
            runtime.frame(1.0 / 120.0);
        }
        assert_eq!(
            runtime
                .state
                .cell_editor
                .as_ref()
                .and_then(|editor| editor.target.as_ref())
                .map(|target| target.row_identity.as_str()),
            Some(source_id.as_str())
        );
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        command(&mut runtime, 'c');
        assert!(clipboard
            .text()
            .as_deref()
            .is_some_and(|text| text.contains("payment.authorized")));
        let selected_csv = runtime.state.grid.selected_rows_csv().unwrap();
        assert!(selected_csv.contains("1002,payment.authorized"));

        clear_table_sort(&mut runtime.state);
        assert!(!runtime.state.grid.local_sort_enabled());
        assert!(runtime.state.browse.local_sort.is_none());
        assert_eq!(runtime.state.browse.sort, server_sort);
        let restored_matches = [1usize, 4, 7, 10].map(|source| {
            runtime
                .state
                .grid
                .row_identity_at(source)
                .unwrap()
                .to_owned()
        });
        let visible_matches = (0..4)
            .map(|visible| {
                runtime
                    .state
                    .grid
                    .visible_row_identity_at(visible)
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_eq!(visible_matches, restored_matches);
    }

    #[test]
    fn durable_browse_sort_restores_on_reopen_and_stays_table_scoped() {
        use my_dbms_ffi::TableSortDirection;
        let engine = isolated_test_engine("durable-sort-restore");
        let profile = engine
            .save_profile(my_dbms_ffi::ConnectionProfileInput {
                id: "pref-profile".into(),
                name: "pref-profile".into(),
                host: "localhost".into(),
                port: 3306,
                username: "u".into(),
                password: String::new(),
                replace_saved_password: true,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            })
            .expect("profile saves");
        let sort = TableSortInput {
            column: "event_time".into(),
            direction: TableSortDirection::Descending,
        };
        engine
            .save_table_browse_preference(
                profile.id.clone(),
                "tenant".into(),
                "events".into(),
                TableBrowsePreferenceRecord {
                    filters: vec![TableFilterInput {
                        column: "event".into(),
                        operator: TableFilterOperator::Contains,
                        value: Some("invoice".into()),
                        second_value: None,
                    }],
                    sort: Some(sort.clone()),
                },
            )
            .expect("preference saves");

        let saved = engine
            .read_table_browse_preference(profile.id.clone(), "tenant".into(), "events".into())
            .expect("read")
            .expect("present");
        let mut fresh = browse::BrowseState::default();
        fresh.local_sort = Some(TableSortInput {
            column: "note".into(),
            direction: TableSortDirection::Ascending,
        });
        assert!(apply_saved_browse_preference(&mut fresh, Some(saved)));
        assert_eq!(fresh.sort, Some(sort.clone()));
        assert_eq!(
            fresh.filters,
            vec![TableFilterInput {
                column: "event".into(),
                operator: TableFilterOperator::Contains,
                value: Some("invoice".into()),
                second_value: None,
            }],
            "reopening a table restores its saved filters"
        );
        assert!(
            fresh.secondary_sorts.is_empty(),
            "the durable preference cannot restore in-memory secondary sorts"
        );
        assert_eq!(
            fresh.local_sort.as_ref().map(|value| value.column.as_str()),
            Some("note"),
            "the durable record carries only the database sort"
        );

        for (other_profile, other_database, other_table) in [
            ("other-profile", "tenant", "events"),
            ("pref-profile", "other-tenant", "events"),
            ("pref-profile", "tenant", "other_table"),
        ] {
            assert!(engine
                .read_table_browse_preference(
                    other_profile.into(),
                    other_database.into(),
                    other_table.into()
                )
                .ok()
                .flatten()
                .is_none());
        }

        let mut with_memory_sort = browse::BrowseState::default();
        with_memory_sort.sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Ascending,
        });
        assert!(!apply_saved_browse_preference(
            &mut with_memory_sort,
            Some(TableBrowsePreferenceRecord {
                filters: Vec::new(),
                sort: Some(sort.clone()),
            })
        ));
        assert_eq!(
            with_memory_sort
                .sort
                .as_ref()
                .map(|value| value.column.as_str()),
            Some("id"),
            "in-memory per-tab sort wins over the durable default"
        );
        let mut unsaved = browse::BrowseState::default();
        assert!(!apply_saved_browse_preference(&mut unsaved, None));
        assert!(unsaved.sort.is_none());
    }

    #[test]
    fn browse_save_guard_aborts_on_preference_or_revision_change() {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.database = Some("d".into());
        state.table = Some("t".into());
        let sort = Some(TableSortInput {
            column: "event_time".into(),
            direction: TableSortDirection::Ascending,
        });
        state.browse.sort = sort.clone();
        let key = ("p".into(), "d".into(), "t".into());
        let revision = browse_preference_revision(&state, &key);
        let existing = Some(TableBrowsePreferenceRecord {
            filters: vec![TableFilterInput {
                column: "id".into(),
                operator: TableFilterOperator::Equal,
                value: Some("4".into()),
                second_value: None,
            }],
            sort: None,
        });
        let check = |state: &State| {
            browse_save_still_current(
                state,
                "p",
                "d",
                "t",
                &[],
                &sort,
                revision,
                &existing,
                &existing,
            )
        };
        assert!(check(&state), "an unchanged preference is safe to write");

        let rechecked = Some(TableBrowsePreferenceRecord {
            filters: Vec::new(),
            sort: None,
        });
        assert!(
            !browse_save_still_current(
                &state,
                "p",
                "d",
                "t",
                &[],
                &sort,
                revision,
                &existing,
                &rechecked
            ),
            "a preference changed between reads aborts the sort write"
        );

        let mut filter_moved = State::default();
        filter_moved.profile = Some("p".into());
        filter_moved.database = Some("d".into());
        filter_moved.table = Some("t".into());
        filter_moved.browse.sort = sort.clone();
        filter_moved.browse.filters = vec![TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("5".into()),
            second_value: None,
        }];
        assert!(
            !check(&filter_moved),
            "a filter change aborts the snapshot write"
        );

        bump_browse_preference_revision(&mut state, key);
        assert!(!check(&state), "a concurrent forget bumps the revision");

        let mut stale = State::default();
        stale.profile = Some("other".into());
        stale.database = Some("d".into());
        stale.table = Some("t".into());
        stale.browse.sort = sort.clone();
        assert!(!check(&stale), "a context switch still fences the write");
    }

    #[test]
    fn page_local_sort_is_cleared_when_next_page_is_requested() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("clear-local-sort-next-page"));
        header_menu_sort(
            &mut state,
            "event",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert!(state.browse.local_sort.is_some());
        assert!(state.grid.local_sort_enabled());
        let generation = state.local_sort_generation;

        next_page(&mut state);

        assert!(state.browse.local_sort.is_none());
        assert!(!state.browse.local_sort_enabled);
        assert!(!state.grid.local_sort_enabled());
        assert!(state.local_sort_generation > generation);
    }

    #[test]
    fn secondary_database_sorts_extend_primary_and_clear_resets_everything() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("secondary-sort-list"));
        let mut tx = Tx::default();

        header_menu_sort(
            &mut state,
            "tenant_id",
            grid::HeaderSortScope::Database,
            SortDir::Ascending,
            &mut tx,
        );
        assert_eq!(
            state.browse.sort.as_ref().map(|sort| sort.column.as_str()),
            Some("tenant_id")
        );
        assert!(state.browse.secondary_sorts.is_empty());

        header_menu_sort(
            &mut state,
            "event_time",
            grid::HeaderSortScope::SecondaryDatabase,
            SortDir::Descending,
            &mut tx,
        );
        header_menu_sort(
            &mut state,
            "id",
            grid::HeaderSortScope::SecondaryDatabase,
            SortDir::Ascending,
            &mut tx,
        );
        assert_eq!(
            state
                .browse
                .secondary_sorts
                .iter()
                .map(|sort| sort.column.as_str())
                .collect::<Vec<_>>(),
            vec!["event_time", "id"]
        );
        assert_eq!(
            state.browse.secondary_sorts[0].direction,
            TableSortDirection::Descending
        );

        header_menu_sort(
            &mut state,
            "event_time",
            grid::HeaderSortScope::SecondaryDatabase,
            SortDir::Ascending,
            &mut tx,
        );
        assert_eq!(state.browse.secondary_sorts.len(), 2, "no duplicate keys");
        assert_eq!(
            state.browse.secondary_sorts[0].direction,
            TableSortDirection::Ascending,
            "retargeting keeps priority position"
        );

        header_menu_sort(
            &mut state,
            "created_at",
            grid::HeaderSortScope::Database,
            SortDir::Descending,
            &mut tx,
        );
        assert!(
            state.browse.secondary_sorts.is_empty(),
            "a new primary starts a fresh priority list"
        );

        header_menu_sort(
            &mut state,
            "event_time",
            grid::HeaderSortScope::SecondaryDatabase,
            SortDir::Descending,
            &mut tx,
        );
        assert_eq!(state.browse.secondary_sorts.len(), 1);
        clear_table_sort(&mut state);
        assert!(state.browse.sort.is_none());
        assert!(
            state.browse.secondary_sorts.is_empty(),
            "Clear Sort resets the whole in-memory list"
        );
    }

    fn keyset_test_cursor(value: &str) -> Vec<PrimaryKeyValueInput> {
        vec![PrimaryKeyValueInput {
            column: "id".into(),
            value: value.into(),
        }]
    }

    #[test]
    fn next_page_keeps_the_keyset_cursor_and_consumes_the_one_shot_mode() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.offset = 0;
        state.browse.keyset_cursor = Some(keyset_test_cursor("25"));
        state.browse.fetch_mode = browse::PageFetchMode::Offset;

        next_page(&mut state);

        assert_eq!(state.browse.offset, 25);
        assert_eq!(state.browse.keyset_cursor, Some(keyset_test_cursor("25")));
        assert_eq!(
            state.browse.fetch_mode,
            browse::PageFetchMode::Offset,
            "the keyset intent is consumed by the request, not retained"
        );
    }

    #[test]
    fn previous_page_jump_and_custom_sort_stay_on_offset_and_drop_the_cursor() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);

        previous_page(&mut state);
        assert!(state.browse.keyset_cursor.is_none());

        state.browse.offset = 50;
        state.browse.keyset_cursor = Some(keyset_test_cursor("50"));
        select_page_size(&mut state, "50", &mut Tx::default());
        assert!(
            state.browse.keyset_cursor.is_none(),
            "page jump uses OFFSET"
        );

        state.browse.keyset_cursor = Some(keyset_test_cursor("50"));
        header_menu_sort(
            &mut state,
            "id",
            grid::HeaderSortScope::Database,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert!(
            state.browse.keyset_cursor.is_none(),
            "custom sort uses OFFSET"
        );

        state.browse.keyset_cursor = Some(keyset_test_cursor("50"));
        next_page(&mut state);
        assert!(
            state.browse.keyset_cursor.is_none(),
            "Next under a custom sort stays on OFFSET"
        );
    }

    #[test]
    fn completed_keyset_page_installs_and_retains_cursor_for_a_revisited_table() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 2;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let cursor = keyset_test_cursor("25");
        let prepared = grid::prepare_page("browse:keyset", &primary_key_page(&[25]), None).unwrap();
        complete_table_page(
            &mut state,
            PageCompletion {
                profile: "fixture-profile".into(),
                database: "fixture_database".into(),
                table: "fixture_events".into(),
                tab_id,
                session_id,
                generation: 2,
                key,
                presentation_key,
                displayed_request: TableBrowseInput {
                    offset: 25,
                    page_size: BrowsePageSize::TwentyFive,
                    filters: Vec::new(),
                    sort: None,
                    default_sort: None,
                },
                result: Ok((prepared, true, false, 1, 25, None, Some(cursor.clone()))),
                timestamp_handle: handle,
                refresh_status: None,
            },
        );
        assert_eq!(state.browse.offset, 25);
        assert_eq!(state.browse.keyset_cursor, Some(cursor.clone()));

        let ui_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        state.ui_sessions.save(ui_key, state.browse.clone());
        state.browse = browse::BrowseState::default();
        tabs_host::restore_active(&mut state, false);
        assert_eq!(state.browse.keyset_cursor, Some(cursor.clone()));

        next_page(&mut state);
        assert_eq!(
            state.browse.keyset_cursor,
            Some(cursor),
            "a revisit keeps the cursor so the next page continues by key"
        );
    }

    #[test]
    fn page_local_sort_is_cleared_when_a_filter_is_applied() {
        use crate::filter_editor::FilterEditorEffect;
        use crate::filter_editor_view::FilterEditorHost;

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("clear-local-sort-filter-apply"));
        header_menu_sort(
            &mut state,
            "event",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert!(state.browse.local_sort.is_some());

        state.filter_editor_effect(FilterEditorEffect::Apply(vec![TableFilterInput {
            column: "event".into(),
            operator: TableFilterOperator::Equal,
            value: Some("invoice.created".into()),
            second_value: None,
        }]));

        assert!(state.browse.local_sort.is_none());
        assert!(!state.browse.local_sort_enabled);
        assert!(!state.grid.local_sort_enabled());
        assert_eq!(state.browse.offset, 0);
        assert_eq!(state.browse.filters.len(), 1);
    }

    #[test]
    fn current_page_sort_applies_without_refetch_until_a_fresh_page() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let page_generation = state.page_generation;
        let original = (0..state.grid.row_count())
            .map(|index| {
                state
                    .grid
                    .visible_row_identity_at(index)
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();

        header_menu_sort(
            &mut state,
            "event",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert_eq!(state.page_generation, page_generation);
        assert!(state.browse.local_sort.is_some());
        assert!(state.grid.local_sort_enabled());

        assert!(state.grid.apply_local_sort("event", SortDir::Ascending));
        let sorted = (0..state.grid.row_count())
            .map(|index| {
                state
                    .grid
                    .visible_row_identity_at(index)
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        assert_ne!(sorted, original);
        assert_eq!(state.page_generation, page_generation);
        assert_eq!(
            (0..state.grid.row_count())
                .map(|index| state
                    .grid
                    .visible_row_identity_at(index)
                    .unwrap()
                    .to_owned())
                .collect::<Vec<_>>(),
            sorted
        );
    }

    #[test]
    fn runtime_browse_diff_refresh_is_contextual_and_tab_close_resets_baseline() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        let tab_a = runtime.state.tabs.as_ref().unwrap().active().id.clone();
        let context_a = tabs_host::contextual_ui_key(
            &runtime.state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );

        install_browse_diff(
            &mut runtime.state,
            context_a.clone(),
            Some(diff_page_for_context(
                &context_a,
                &[(1001, "invoice.created"), (1002, "payment.authorized")],
            )),
        );
        assert!(runtime.state.grid.diff().is_none());
        install_browse_diff(
            &mut runtime.state,
            context_a.clone(),
            Some(diff_page_for_context(
                &context_a,
                &[
                    (1001, "payment.authorized"),
                    (1002, "payment.authorized"),
                    (1013, "payment.captured"),
                ],
            )),
        );
        let first_diff = runtime.state.grid.diff().unwrap();
        assert_eq!(first_diff.added_rows, vec![2]);
        assert_eq!(
            first_diff.changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );

        clear_browse_diff(&mut runtime.state, &context_a);
        assert!(runtime.state.grid.diff().is_none());
        install_browse_diff(
            &mut runtime.state,
            context_a.clone(),
            Some(diff_page_for_context(
                &context_a,
                &[(1001, "payment.failed"), (1002, "payment.authorized")],
            )),
        );
        assert_eq!(
            runtime.state.grid.diff().unwrap().changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );

        tabs_host::add(&mut runtime.state);
        let tab_b = runtime.state.tabs.as_ref().unwrap().active().id.clone();
        let context_b = tabs_host::contextual_ui_key(
            &runtime.state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        assert_ne!(tab_a, tab_b);
        assert_ne!(context_a, context_b);
        install_browse_diff(
            &mut runtime.state,
            context_b.clone(),
            Some(diff_page_for_context(
                &context_b,
                &[(1001, "new tab baseline")],
            )),
        );
        assert!(runtime.state.grid.diff().is_none());
        install_browse_diff(
            &mut runtime.state,
            context_b.clone(),
            Some(diff_page_for_context(
                &context_b,
                &[(1001, "new tab changed")],
            )),
        );
        assert_eq!(
            runtime.state.grid.diff().unwrap().changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );

        tabs_host::close(&mut runtime.state, &tab_b, &mut Tx::default());
        assert_eq!(runtime.state.tabs.as_ref().unwrap().active().id, tab_a);
        install_browse_diff(
            &mut runtime.state,
            context_b.clone(),
            Some(diff_page_for_context(
                &context_b,
                &[(1001, "after tab close")],
            )),
        );
        assert!(runtime.state.grid.diff().is_none());

        install_browse_diff(
            &mut runtime.state,
            context_a.clone(),
            Some(diff_page_for_context(
                &context_a,
                &[(1001, "payment.refunded"), (1002, "payment.authorized")],
            )),
        );
        assert_eq!(
            runtime.state.grid.diff().unwrap().changed_cells,
            vec![snapshot_diff::DiffCell { row: 0, column: 1 }]
        );
    }

    #[test]
    fn mounted_selected_export_copies_typed_json_and_csv_options_for_exact_source_rows() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.grid.set_find_query("payment".into());
        let second = state.grid.visible_row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(second);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_export_selected(&mut runtime);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("export-copy-csv")));
        click_element(&mut runtime, "export-copy-json");
        settle_worker(&mut runtime);
        let json = clipboard.text().expect("JSON copied").to_string();
        assert!(json.contains("payment.captured"));
        assert!(!json.contains("invoice.created"));

        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-toggle-headers");
        click_element(&mut runtime, "export-copy-csv");
        settle_worker(&mut runtime);
        let csv = clipboard.text().expect("CSV copied").to_string();
        assert!(
            csv.starts_with("1005,payment.captured"),
            "copied csv: {csv:?}"
        );
        assert!(!csv.starts_with("id,event,"));
    }

    #[test]
    fn mounted_selected_export_copies_markdown_table() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let row = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(row);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_export_selected(&mut runtime);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("export-copy-markdown")));
        click_element(&mut runtime, "export-copy-markdown");
        settle_worker(&mut runtime);
        let markdown = clipboard.text().expect("Markdown copied").to_string();
        assert!(
            markdown.starts_with("| id | event | state | created_at | payload |\n| --- |"),
            "copied markdown: {markdown:?}"
        );
        assert!(markdown.contains("| 1002 | payment.authorized |"));
    }

    #[test]
    fn mounted_current_view_sql_copies_last_applied_bounded_query() {
        use my_dbms_ffi::{
            BrowsePageSize, TableBrowseInput, TableFilterInput, TableFilterOperator,
            TableSortDirection, TableSortInput,
        };

        let artifact_dir = std::env::temp_dir().join(format!(
            "mydbms-rune-current-view-sql-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&artifact_dir);
        std::fs::create_dir_all(&artifact_dir).unwrap();
        let state_path = artifact_dir.join("state.sqlite");
        let engine = ExplorerEngine::open(state_path.to_string_lossy().into_owned())
            .expect("isolated test engine");

        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(0).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        state.engine = Some(engine.clone());
        state.database = Some("tenant`archive".into());
        state.table = Some("order`items".into());
        let applied = TableBrowseInput {
            offset: 50,
            page_size: BrowsePageSize::Fifty,
            sort: Some(TableSortInput {
                column: "event".into(),
                direction: TableSortDirection::Ascending,
            }),
            filters: vec![TableFilterInput {
                column: "event".into(),
                operator: TableFilterOperator::Contains,
                value: Some("O'Reilly\\path".into()),
                second_value: None,
            }],
            default_sort: None,
        };
        state.displayed_browse_request = Some(DisplayedBrowseRequest {
            context: SelectedExportContext::capture(&state),
            input: applied.clone(),
        });
        state.browse.filters = vec![TableFilterInput {
            column: "event".into(),
            operator: TableFilterOperator::Equal,
            value: Some("draft-must-not-appear".into()),
            second_value: None,
        }];
        // A current-page sort changes presentation only; the copied SQL must
        // retain the exact database request that produced the displayed page.
        state.browse.local_sort = Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Descending,
        });

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_export_selected(&mut runtime);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|element| { element.key.as_deref() == Some("export-copy-current-view-sql") }));
        let panel = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("export-panel"))
            .expect("mounted export panel");
        assert!(panel.rect[0] >= 0.0 && panel.rect[1] >= 0.0);
        assert!(panel.rect[0] + panel.rect[2] <= 900.0);
        assert!(panel.rect[1] + panel.rect[3] <= 620.0);
        click_element(&mut runtime, "export-copy-current-view-sql");
        settle_worker(&mut runtime);

        let sql = clipboard
            .text()
            .expect("current-view SQL copied")
            .to_string();
        assert!(
            sql.contains("FROM `tenant``archive`.`order``items`"),
            "{sql}"
        );
        assert!(
            sql.contains("LOCATE('O''Reilly\\\\path', `event`) > 0"),
            "{sql}"
        );
        assert!(
            sql.contains("ORDER BY `order``items`.`event` ASC LIMIT 50 OFFSET 50"),
            "{sql}"
        );
        assert!(!sql.contains("draft-must-not-appear"), "{sql}");
        assert!(!sql.contains("ORDER BY `order``items`.`id` DESC"), "{sql}");
        assert_eq!(runtime.state.status, "Current-view SQL copied");

        let mut query_state = State::default();
        fixture_sql_scene(&mut query_state);
        query_state.export_open = true;
        let query_runtime = Runtime::new(query_state, view, (900.0, 620.0), Env::new(false, 1.0));
        assert!(!query_runtime
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("export-copy-current-view-sql") }));

        drop(query_runtime);
        drop(runtime);
        drop(engine);
        let _ = std::fs::remove_dir_all(artifact_dir);
    }

    #[test]
    fn mounted_selected_export_honors_confirmed_save_after_switching_tabs() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        tabs_host::navigation_changed(&mut state);
        let row = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(row);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-save-csv");
        assert!(runtime.file_dialog().is_some());
        tabs_host::add(&mut runtime.state);
        runtime.state.status = "Destination tab status".into();
        let path =
            std::env::temp_dir().join(format!("mydbms-selected-export-{}.csv", std::process::id()));
        runtime.resolve_file_dialog(Some(path.clone())).unwrap();
        runtime.frame(1.0 / 60.0);
        let content = std::fs::read_to_string(&path).expect("confirmed captured export written");
        std::fs::remove_file(&path).unwrap();
        assert!(content.contains("payment.authorized"));
        assert!(!content.contains("invoice.created"));
        assert_eq!(runtime.state.status, "Destination tab status");
        assert!(runtime.state.error.is_none());
    }

    #[test]
    fn mounted_selected_export_cancelled_save_does_not_write_or_change_browse_state() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let page_generation = state.page_generation;
        let row_count = state.grid.row_count();
        let selection = state.grid.selected_row_indices();

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-save-csv");
        assert!(runtime.file_dialog().is_some());

        runtime.resolve_file_dialog(None).unwrap();
        runtime.frame(1.0 / 60.0);

        assert!(runtime.file_dialog().is_none());
        assert!(runtime.state.error.is_none());
        assert_ne!(runtime.state.status, "Selected rows exported");
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.row_count(), row_count);
        assert_eq!(runtime.state.grid.selected_row_indices(), selection);
    }

    #[test]
    fn mounted_selected_export_write_failure_is_reported_without_changing_browse_state() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.error = Some("Earlier workspace failure".into());
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let page_generation = state.page_generation;
        let row_count = state.grid.row_count();
        let selection = state.grid.selected_row_indices();
        let missing_parent = std::env::temp_dir().join(format!(
            "mydbms-selected-export-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = missing_parent.join("fixture_events.csv");
        assert!(!missing_parent.exists());

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-save-csv");
        assert!(runtime.file_dialog().is_some());

        runtime.resolve_file_dialog(Some(path.clone())).unwrap();
        runtime.frame(1.0 / 60.0);

        assert!(runtime
            .state
            .selected_export_error
            .as_deref()
            .is_some_and(|error| error.contains("Could not write export file")));
        assert_eq!(
            runtime.state.error.as_deref(),
            Some("Earlier workspace failure")
        );
        assert!(runtime.elements().iter().any(|node| {
            node.key.as_deref() == Some("export-panel-error")
                && node
                    .text
                    .as_deref()
                    .is_some_and(|text| text.contains("Could not write export file"))
        }));
        assert!(!missing_parent.exists());
        assert!(!path.exists());
        assert_eq!(runtime.state.page_generation, page_generation);
        assert_eq!(runtime.state.grid.row_count(), row_count);
        assert_eq!(runtime.state.grid.selected_row_indices(), selection);
    }

    #[test]
    fn export_write_failure_status_omits_filesystem_path_and_raw_error() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let missing_parent = std::env::temp_dir().join(format!(
            "mydbms-export-redaction-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let file_name = "secret-tenant-rows.csv";
        let path = missing_parent.join(file_name);
        assert!(!missing_parent.exists());

        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-save-csv");
        runtime.resolve_file_dialog(Some(path.clone())).unwrap();
        runtime.frame(1.0 / 60.0);

        let message = runtime
            .state
            .selected_export_error
            .as_deref()
            .expect("export failure status");
        assert!(message.contains("Could not write export file"));
        assert!(!message.contains(file_name));
        assert!(!message.contains(&*missing_parent.to_string_lossy()));
        assert!(!message.contains("No such file"));
        assert!(!message.contains("(os error"));
        assert!(!path.exists());
    }

    #[test]
    fn current_view_sql_copy_status_includes_detail_message() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.update(|state, tx| {
            finish_current_view_sql_copy(state, tx, Ok("SELECT 1".into()), false);
        });
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.status, "Current-view SQL copied");
        assert_eq!(
            runtime.state.status_detail.as_deref(),
            Some("Copied the SQL for the current table view to the clipboard.")
        );
        assert!(runtime.elements().iter().any(|node| {
            node.key.as_deref() == Some("browse-status-detail")
                && node.text.as_deref()
                    == Some("Copied the SQL for the current table view to the clipboard.")
        }));
    }

    #[test]
    fn mounted_selected_export_rejects_truncated_source_row_without_copying() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let truncated = state.grid.row_identity_at(2).unwrap().to_owned();
        state.grid.table_state_mut().select(truncated);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-copy-json");
        settle_worker(&mut runtime);
        assert!(runtime
            .state
            .selected_export_error
            .as_deref()
            .is_some_and(|e| e.contains("TruncatedPreview")));
        assert!(clipboard.text().is_none());
    }

    #[test]
    fn mounted_selected_export_failure_after_panel_dismissal_remains_visible() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.error = Some("Earlier workspace failure".into());
        let selected = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(selected);
        let missing_parent = std::env::temp_dir().join(format!(
            "mydbms-export-dismissed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        click_export_selected(&mut runtime);
        click_element(&mut runtime, "export-save-csv");
        runtime.update(|state, _| state.export_open = false);
        runtime
            .resolve_file_dialog(Some(missing_parent.join("rows.csv")))
            .unwrap();
        runtime.frame(1.0 / 60.0);
        let error = runtime.state.error.as_deref().expect("workspace error");
        assert!(error.contains("Could not write export file"));
        assert!(error.contains("Earlier workspace failure"));
        assert!(runtime
            .state
            .selected_export_error
            .as_deref()
            .is_some_and(|message| error.ends_with(message)));
        assert!(runtime
            .elements()
            .iter()
            .any(|node| node.text.as_deref() == Some(error)));
    }

    #[test]
    fn query_export_uses_query_snapshot_and_disables_insert_without_source_table() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let row = state.query_grid.row_identity_at(0).unwrap().to_owned();
        state.query_grid.table_state_mut().select(row);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.use_clipboard(&clipboard);
        click_element(&mut runtime, "query-export-open");
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("export-copy-insert-sql")));
        click_element(&mut runtime, "export-copy-insert-sql");
        assert!(clipboard.text().is_none());
        click_element(&mut runtime, "export-copy-csv");
        settle_worker(&mut runtime);
        let csv = clipboard.text().expect("query CSV copied");
        assert!(csv.contains("email"));
        assert!(!csv.contains("fixture_events"));
    }

    #[test]
    fn export_modal_count_uses_active_query_grid_selection() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let browse_row = state.grid.row_identity_at(0).unwrap().to_owned();
        state.grid.table_state_mut().select(browse_row);
        let query_row = state.query_grid.row_identity_at(0).unwrap().to_owned();
        state.query_grid.table_state_mut().select(query_row);
        assert_eq!(state.grid.selected_row_indices().len(), 1);
        assert_eq!(state.query_grid.selected_row_indices().len(), 1);
        assert_eq!(selected_export_count(&state), 1);
        state.query_grid.table_state_mut().clear_selection();
        assert_eq!(selected_export_count(&state), 0);
    }

    #[test]
    fn selected_export_title_reports_picked_column_scope() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let row = state.grid.row_identity_at(0).unwrap().to_owned();
        state.grid.table_state_mut().select(row);
        state.grid.select_column(1);
        state.export_open = true;
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let title = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("export-title"))
            .unwrap();
        assert_eq!(
            title.text.as_deref(),
            Some("Export 1 selected row, 1 selected column")
        );
        runtime.state.grid.clear_column_selection();
        runtime.frame(1.0 / 60.0);
        let title = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("export-title"))
            .unwrap();
        assert_eq!(title.text.as_deref(), Some("Export 1 selected row"));
    }

    #[test]
    fn selected_export_title_pluralizes_rows() {
        assert_eq!(
            export_chooser_title(false, 1, None),
            "Export 1 selected row"
        );
        assert_eq!(
            export_chooser_title(false, 4, None),
            "Export 4 selected rows"
        );
        assert_eq!(export_chooser_title(true, 4, None), "Export all 4 rows");
        assert_eq!(
            export_chooser_title(false, 2, Some(3)),
            "Export 2 selected rows, 3 selected columns"
        );
    }

    #[test]
    fn cmd_c_on_query_grid_copies_query_rows_without_browse_selection() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let browse_row = state.grid.row_identity_at(1).unwrap().to_owned();
        state.grid.table_state_mut().select(browse_row);
        let browse_csv = state.grid.selected_rows_csv().unwrap();
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "gridcell" && element.path.contains("sql-results"))
            .expect("SQL result grid cell")
            .rect;
        let point = (cell[0] + cell[2] / 2.0, cell[1] + cell[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        let expected = runtime.state.query_grid.selected_rows_csv().unwrap();
        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(expected.as_str())
        );
        assert!(expected.contains("synthetic@example.test"));
        assert_eq!(runtime.state.grid.selected_rows_csv().unwrap(), browse_csv);
        assert!(runtime.state.error.is_none());
    }

    #[test]
    fn cmd_c_with_browse_page_present_respects_focused_text_and_grid() {
        let clipboard = rune::clipboard::memory();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let first_row = state.grid.row_identity_at(0).unwrap().to_owned();
        state.grid.table_state_mut().select(first_row);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.use_clipboard(&clipboard);
        click_element(&mut runtime, "filter-value");
        type_into(&mut runtime, "invoice");
        command(&mut runtime, 'a');
        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("invoice")
        );
        assert!(runtime.state.error.is_none());

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let first_row = state.grid.row_identity_at(0).unwrap().to_owned();
        state.grid.table_state_mut().select(first_row);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        // Rune exposes the rendered Table as gridcells rather than a separate
        // focusable wrapper control. Click a real cell so the shortcut sees
        // the same grid focus that a native pointer interaction produces.
        let cell = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "gridcell")
            .expect("browse grid renders a cell")
            .rect;
        let point = (cell[0] + cell[2] / 2.0, cell[1] + cell[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        let expected_csv = runtime.state.grid.selected_rows_csv().unwrap();
        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some(expected_csv.as_str())
        );
        assert!(runtime.state.error.is_none());

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.route = Route::Sql;
        state.query_model.editor = TextEdit::new("SELECT 1;");
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.use_clipboard(&clipboard);
        click_element(&mut runtime, "sql-editor");
        command(&mut runtime, 'a');
        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("SELECT 1;")
        );
        assert!(runtime.state.error.is_none());

        let mut state = State::default();
        fixture_profile_editor_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let profile_elements = runtime.elements();
        let name = profile_elements
            .into_iter()
            .find(|e| {
                e.role == "textbox"
                    && e.label.as_deref() == Some("Profile name")
                    && e.path.contains("profile-editor")
            })
            .expect("profile name text field is mounted");
        let (x, y) = (
            name.rect[0] + name.rect[2] / 2.0,
            name.rect[1] + name.rect[3] / 2.0,
        );
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        command(&mut runtime, 'a');
        command(&mut runtime, 'c');
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("Fixture connection")
        );
        assert!(runtime.state.error.is_none());
    }

    #[test]
    fn duplicate_profile_names_map_to_distinct_stable_profile_ids() {
        let profiles = vec![
            ConnectionProfileRecord {
                id: "profile-a".into(),
                name: "Production".into(),
                host: "a.example.invalid".into(),
                port: 3306,
                username: "user-a".into(),
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            },
            ConnectionProfileRecord {
                id: "profile-b".into(),
                name: "Production".into(),
                host: "b.example.invalid".into(),
                port: 3306,
                username: "user-b".into(),
                access_mode: ProfileAccessMode::ReadWrite,
                tls_mode: ProfileTlsMode::Required,
                default_database: None,
                folder: None,
                engine: ProfileEngine::MySql,
                d1_account_id: None,
            },
        ];

        assert_eq!(
            profile_option_label(&profiles, 0).as_deref(),
            Some("Production (1)")
        );
        assert_eq!(
            profile_option_label(&profiles, 1).as_deref(),
            Some("Production (2)")
        );
        assert_eq!(
            profile_id_for_option(&profiles, "Production (1)").as_deref(),
            Some("profile-a")
        );
        assert_eq!(
            profile_id_for_option(&profiles, "Production (2)").as_deref(),
            Some("profile-b")
        );
    }

    #[test]
    fn profile_error_messages_are_distinct_actionable_and_redacted() {
        use engine::ProfileActionErrorKind as Kind;
        let test = profile_editor::ProfileEditorAction::Test;
        let timeout = profile_action_error_message(Kind::TimedOut, test);
        let failed = profile_action_error_message(Kind::ConnectionFailed, test);
        assert_ne!(timeout, failed);
        assert_eq!(timeout, "Connection timed out.");
        assert_eq!(failed, "Connection failed.");
        let unverifiable = profile_action_error_message(Kind::DefaultDatabaseUnverifiable, test);
        assert_eq!(
            unverifiable,
            "The connection succeeded, but the default database could not be verified."
        );
        let no_password = profile_action_error_message(Kind::SavedPasswordUnavailable, test);
        assert_eq!(
            no_password,
            "The saved password for this profile is unavailable."
        );
        for message in [
            timeout,
            failed,
            unverifiable,
            no_password,
            profile_action_error_message(Kind::InvalidProfile, test),
            profile_action_error_message(Kind::Persistence, test),
            profile_action_error_message(Kind::Initialization, test),
            profile_action_error_message(Kind::InvalidConnectionTimeout, test),
            profile_action_error_message(Kind::Other, test),
        ] {
            assert!(!message.contains("MySQL"), "{message}");
            assert!(!message.contains("D1"), "{message}");
            assert!(!message.contains('/'), "{message}");
            assert!(!message.contains("db.example"), "{message}");
        }
        assert_eq!(
            profile_action_error_message(Kind::Other, profile_editor::ProfileEditorAction::Save),
            "Profile could not be saved."
        );
    }

    #[test]
    fn profile_editor_completion_requires_matching_session_and_generation() {
        let mut state = State::default();
        state.profile_editor_session_id = 1;
        state.profile_editor = Some(profile_editor::ProfileEditorState::default());
        let old_generation = state
            .profile_editor
            .as_mut()
            .unwrap()
            .begin(profile_editor::ProfileEditorAction::Save);

        open_new_profile(&mut state);
        let editor = state.profile_editor.as_mut().unwrap();
        editor.form.name = "Newer draft".into();
        let newer_generation = editor.begin(profile_editor::ProfileEditorAction::Save);
        assert_eq!(newer_generation, old_generation);

        complete_profile_editor_action(
            &mut state,
            1,
            old_generation,
            profile_editor::ProfileEditorAction::Save,
            None,
            Ok(engine::ProfileEditorResult::Saved(
                ConnectionProfileRecord {
                    id: "old-profile".into(),
                    name: "Saved old draft".into(),
                    host: "db.example.test".into(),
                    port: 3306,
                    username: "fixture".into(),
                    access_mode: ProfileAccessMode::ReadOnly,
                    tls_mode: ProfileTlsMode::Preferred,
                    default_database: None,
                    folder: None,
                    engine: ProfileEngine::MySql,
                    d1_account_id: None,
                },
            )),
        );

        let active = state.profile_editor.as_ref().unwrap();
        assert_eq!(active.form.name, "Newer draft");
        assert!(matches!(
            active.status,
            profile_editor::ProfileEditorStatus::Working { generation, .. }
                if generation == newer_generation
        ));
        assert_eq!(state.profiles[0].name, "Saved old draft");
    }

    #[test]
    fn new_and_edit_profile_actions_create_the_expected_drafts() {
        let mut state = State::default();
        open_new_profile(&mut state);
        assert!(
            state
                .profile_editor
                .as_ref()
                .unwrap()
                .form
                .replace_saved_password
        );

        let saved = ConnectionProfileRecord {
            id: "saved-profile".into(),
            name: "Saved profile".into(),
            host: "db.example.test".into(),
            port: 3307,
            username: "fixture".into(),
            access_mode: ProfileAccessMode::ReadWrite,
            tls_mode: ProfileTlsMode::Required,
            default_database: Some("tenant".into()),
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        };
        state.profiles.push(saved);
        state.profile = Some("saved-profile".into());
        open_edit_profile(&mut state);
        let form = &state.profile_editor.as_ref().unwrap().form;
        assert_eq!(form.id.as_deref(), Some("saved-profile"));
        assert!(!form.replace_saved_password);
        assert!(form.password.is_empty());
    }

    #[test]
    fn profile_engine_and_tls_selects_open_choose_and_close_from_pointer_clicks() {
        let mut state = State::default();
        fixture_profile_editor_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));

        click_element(&mut runtime, "profile-engine-trigger");
        assert!(
            runtime
                .state
                .profile_editor
                .as_ref()
                .unwrap()
                .engine_select_open
        );
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("option1")));
        click_element(&mut runtime, "option1");
        let editor = runtime.state.profile_editor.as_ref().unwrap();
        assert_eq!(editor.form.engine, profile_form::ProfileEngine::D1);
        assert!(!editor.engine_select_open);

        click_element(&mut runtime, "profile-engine-trigger");
        click_element(&mut runtime, "option0");
        assert_eq!(
            runtime.state.profile_editor.as_ref().unwrap().form.engine,
            profile_form::ProfileEngine::MySql
        );
        click_element(&mut runtime, "profile-tls-trigger");
        assert!(
            runtime
                .state
                .profile_editor
                .as_ref()
                .unwrap()
                .tls_select_open
        );
        click_element(&mut runtime, "option1");
        let editor = runtime.state.profile_editor.as_ref().unwrap();
        assert_eq!(editor.form.tls_mode, profile_form::ProfileTlsMode::Required);
        assert!(!editor.tls_select_open);
    }

    #[test]
    fn browse_filter_and_page_size_selects_open_choose_and_close_from_pointer_clicks() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));

        click_element(&mut runtime, "filter-column-trigger");
        assert!(runtime.state.filter_column_select_open);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("option1")));
        click_element(&mut runtime, "option1");
        assert_eq!(runtime.state.filter_column.as_deref(), Some("event"));
        assert!(!runtime.state.filter_column_select_open);

        click_element(&mut runtime, "page-size-trigger");
        assert!(runtime.state.page_size_select_open);
        click_element(&mut runtime, "option1");
        assert_eq!(runtime.state.browse.page_size_value(), 50);
        assert!(!runtime.state.page_size_select_open);
    }

    #[test]
    fn page_install_focuses_the_selected_filter_value_unless_another_surface_owns_keys() {
        let app = App::new(AppSpec::new("test", (100.0, 100.0), State::default, view));
        let handle = app.handle();
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.page_generation = 2;
        // Force the filter restore path that a fresh table/context install takes.
        state.filter_editor_key = None;
        let tab_id = tabs_host::active_tab_id(&state);
        let session_id = tabs_host::active_session_id(&state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let presentation_key = tabs_host::contextual_ui_key(
            &state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        let displayed_request = TableBrowseInput {
            offset: 0,
            page_size: BrowsePageSize::TwentyFive,
            filters: Vec::new(),
            sort: None,
            default_sort: None,
        };
        let install = |state: &mut State, handle: &rune::AppHandle<State>, generation| {
            let page =
                grid::prepare_page("browse:filter-focus", &no_primary_key_page("focus"), None)
                    .unwrap();
            complete_table_page(
                state,
                PageCompletion {
                    profile: "fixture-profile".into(),
                    database: "fixture_database".into(),
                    table: "fixture_events".into(),
                    tab_id: tab_id.clone(),
                    session_id: session_id.clone(),
                    generation,
                    key: key.clone(),
                    presentation_key: presentation_key.clone(),
                    displayed_request: displayed_request.clone(),
                    result: Ok((page, false, false, 1, 0, None, None)),
                    timestamp_handle: handle.clone(),
                    refresh_status: None,
                },
            );
        };

        install(&mut state, &handle, 2);
        let selected = state.filter_editor.selected_row.unwrap();
        let row = state
            .filter_editor
            .rows
            .iter()
            .find(|row| row.id == selected)
            .unwrap();
        assert!(
            row.value_edit.focused,
            "page install focuses the filter value"
        );

        state.page_generation = 3;
        state.filter_editor_key = None;
        state.filter_editor.rows[0].value_edit.focused = false;
        state.grid_find_visible = true;
        install(&mut state, &handle, 3);
        assert!(
            !state.filter_editor.rows[0].value_edit.focused,
            "an open find field keeps its own focus"
        );
    }

    #[test]
    fn mounted_multi_filter_editor_applies_only_on_action_and_restores_per_table_drafts() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.tables.push("audit_log".into());
        state.browse.offset = 40;
        state.filter_editor_expanded = true;
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));

        // The default row is disabled. Add a range filter and a second active
        // Add a second active predicate through the mounted editor.
        click_element(&mut runtime, "filter-editor-add");
        let between_id = runtime.state.filter_editor.rows[1].id;
        click_element(&mut runtime, &format!("filter-column-{between_id}-trigger"));
        click_element(&mut runtime, "option0");
        assert_eq!(runtime.state.filter_editor.rows[1].column, "id");
        click_element(
            &mut runtime,
            &format!("filter-operator-{between_id}-trigger"),
        );
        let popup_key = format!("filter-operator-{between_id}-content");
        for _ in 0..12 {
            let popup = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some(popup_key.as_str()))
                .expect("operator popup")
                .rect;
            let option = runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("option8"))
                .expect("Between is in the integer operator list")
                .rect;
            if option[1] >= popup[1] && option[1] + option[3] <= popup[1] + popup[3] {
                break;
            }
            let dy = if option[1] < popup[1] { 30.0 } else { -30.0 };
            runtime.wheel(popup[0] + popup[2] / 2.0, popup[1] + popup[3] / 2.0, dy);
            runtime.frame(1.0 / 60.0);
        }
        click_element(&mut runtime, "option8");
        assert_eq!(
            runtime.state.filter_editor.rows[1].operator,
            filter_editor::FilterOperator::Between
        );
        scroll_filter_to(&mut runtime, &format!("filter-second-value-{between_id}"));
        click_element(&mut runtime, &format!("filter-value-{between_id}"));
        type_into(&mut runtime, "1");
        click_element(&mut runtime, &format!("filter-second-value-{between_id}"));
        type_into(&mut runtime, "9");

        scroll_filter_to_top(&mut runtime);
        click_element(&mut runtime, "filter-editor-add");
        let equal_id = runtime.state.filter_editor.rows[2].id;
        let columns = runtime.state.grid.column_metadata();
        runtime
            .state
            .filter_editor
            .set_column(equal_id, "event".into(), &columns);
        runtime
            .state
            .filter_editor
            .set_operator(equal_id, filter_editor::FilterOperator::Equal);
        runtime
            .state
            .filter_editor
            .edit_value(equal_id, false, "invoice.created".into());
        assert_eq!(runtime.state.browse.filters, Vec::new());
        assert_eq!(runtime.state.filter_editor.applied, Vec::new());
        assert!(!runtime.state.filter_editor.rows[0].enabled);

        scroll_filter_to_top(&mut runtime);
        click_element(&mut runtime, "filter-editor-apply");
        assert_eq!(
            runtime.state.browse.offset,
            0,
            "validation={:?}, rows={:?}",
            runtime.state.filter_editor.validation,
            runtime.state.filter_editor.draft_rows()
        );
        assert_eq!(runtime.state.browse.filters.len(), 2);
        assert_eq!(
            runtime.state.browse.filters[0].operator,
            TableFilterOperator::Between
        );
        assert_eq!(runtime.state.browse.filters[0].value.as_deref(), Some("1"));
        assert_eq!(
            runtime.state.browse.filters[0].second_value.as_deref(),
            Some("9")
        );
        assert_eq!(
            runtime.state.browse.filters[1].operator,
            TableFilterOperator::Equal
        );
        assert_eq!(
            runtime.state.browse.filters[1].value.as_deref(),
            Some("invoice.created")
        );

        // The editor stays mounted after Apply, so Clear is immediately available.
        click_element(&mut runtime, "filter-editor-clear");
        assert!(runtime.state.browse.filters.is_empty());
        assert_eq!(runtime.state.browse.offset, 0);

        // A subsequent uncommitted value survives a visit to another table.
        click_element(&mut runtime, "filter-value");
        type_into(&mut runtime, "draft");
        let stale_generation = runtime.state.page_generation;
        click_element(&mut runtime, "audit_log");
        assert_eq!(runtime.state.table.as_deref(), Some("audit_log"));
        click_element(&mut runtime, "fixture_events");
        assert_eq!(runtime.state.table.as_deref(), Some("fixture_events"));
        assert_eq!(
            runtime.state.filter_editor.rows[0].displayed_value(),
            "draft"
        );
        next_generation(&mut runtime.state.page_generation);
        assert!(!page_completion_is_current(
            &runtime.state,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            "rune-tab-1",
            "rune-tab-session-1",
            stale_generation,
        ));
    }

    #[test]
    fn browse_paging_cluster_is_compact_and_precedes_low_frequency_controls() {
        let mut runtime = Runtime::new(
            browse_controls_one_filter(),
            view,
            (1280.0, 800.0),
            Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let element = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
        };
        let first = element("browse-page-first");
        let previous = element("browse-page-previous");
        let next = element("browse-page-next");
        let scratchpad = element("toggle-scratchpad");
        let cluster = element("browse-page-cluster");
        let page_size = element("page-size-trigger");

        assert!(
            cluster.rect[0] < page_size.rect[0],
            "the pager leads the low-frequency page-size control"
        );
        assert!(first.rect[0] < previous.rect[0] && previous.rect[0] < next.rect[0]);
        assert!(
            scratchpad.rect[0] > next.rect[0],
            "the scratchpad affordance follows the pager: {:?}",
            scratchpad.rect
        );
        for item in [first, previous, next] {
            assert!(item.help.is_some(), "{:?} needs a help label", item.key);
            assert!(
                !matches!(item.text.as_deref(), Some("Previous" | "Next")),
                "paging controls must stay arrow-only"
            );
            assert!(item.rect[2] <= 40.0, "{:?} must stay compact", item.key);
        }
    }

    #[test]
    fn shortcut_tooltips_keep_their_words_and_draw_the_chord_as_keycaps() {
        let mut runtime = Runtime::new(
            browse_controls_one_filter(),
            view,
            (1280.0, 800.0),
            Env::new(false, 1.0),
        );
        runtime.frame(0.0);
        let toggle = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("toggle-scratchpad"))
            .expect("scratchpad toggle mounted");
        // The words stay the same; the chord comes from help_keys instead of
        // being hand-formatted into the label.
        let help = toggle.help.clone().expect("tooltip text");
        assert!(
            help.starts_with("Toggle investigation scratchpad"),
            "{help:?}"
        );
        assert!(!help.contains('('), "no hand-formatted chord: {help:?}");
        let kit = app_kit(&browse_controls_one_filter(), false);
        assert_ne!(
            theme::help_look(&kit),
            rune::HelpLook::system(false),
            "the app's own tooltip look replaces the system one"
        );

        let point = (
            toggle.rect[0] + toggle.rect[2] / 2.0,
            toggle.rect[1] + toggle.rect[3] / 2.0,
        );
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.frame(runtime.help_delay + 0.1);
        let (tip, _) = runtime
            .help_tooltip()
            .expect("the tooltip shows after the delay");
        assert_eq!(tip, "Toggle investigation scratchpad ⇧ ⌘ Y");
    }

    #[test]
    fn last_page_button_jumps_to_final_page() {
        assert_eq!(last_page_offset(25, 212), 200);
        assert_eq!(
            last_page_offset(25, 200),
            175,
            "a full page still starts on a boundary"
        );
        assert_eq!(last_page_offset(25, 1), 0);
        assert_eq!(
            last_page_offset(0, 212),
            0,
            "a zero page size cannot divide"
        );

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        // Bind the visible context first so the polling reconcile keeps the
        // seeded count instead of invalidating it.
        browse_refresh_host::reconcile_count_context(&mut state);
        state
            .row_count
            .seed_count_for_test(row_count_host::CountValue {
                value: 212,
                is_exact: true,
            });
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        let rect = |runtime: &Runtime<State>, key: &str| {
            runtime
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect
        };
        let footer = rect(&runtime, "browse-status-footer");
        let last = rect(&runtime, "browse-page-last");
        // The action cluster overflows the narrow footer, so scroll it into view
        // the same way a user would before pressing.
        runtime.wheel_xy(
            footer[0] + 10.0,
            footer[1] + footer[3] / 2.0,
            footer[0] + footer[2] - last[0] - last[2] - 2.0,
            0.0,
        );
        runtime.frame(0.0);
        click_browse_control(&mut runtime, "browse-page-last");
        assert_eq!(runtime.state.browse.offset, 200);

        // Shift–Command–Right is the chord the button advertises. It must land
        // on the last page, not page forward like plain Command–Right.
        runtime.state.browse.offset = 0;
        runtime.key(rune::KeyEvent {
            key: rune::Key::Right,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.browse.offset, 25, "plain next page");
        runtime.state.browse.offset = 0;
        runtime.key(rune::KeyEvent {
            key: rune::Key::Right,
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.browse.offset, 200);
        runtime.key(rune::KeyEvent {
            key: rune::Key::Right,
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            runtime.state.browse.offset, 225,
            "plain Command–Right still pages next"
        );
    }

    #[test]
    fn status_bar_is_pinned_left_in_the_footer() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut runtime = Runtime::new(
                browse_controls_one_filter(),
                view,
                size,
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let rect = |key: &str| {
                elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key}"))
                    .rect
            };
            let footer = rect("browse-status-footer");
            let count = rect("status-bar-count");
            assert!(
                count[0] >= footer[0] && count[0] + count[2] <= footer[0] + footer[2],
                "status count must sit fully inside the footer at {size:?}: {count:?} / {footer:?}"
            );
            assert!(
                count[0] - footer[0] < 40.0,
                "status count must be pinned at the left edge: {count:?} / {footer:?}"
            );
        }
    }

    #[test]
    fn browse_footer_keeps_pager_and_scratchpad_inside_the_minimum_viewport() {
        let mut runtime = Runtime::new(
            browse_controls_one_filter(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let elements = runtime.elements();
        let rect = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect
        };
        let footer = rect("browse-status-footer");
        for key in ["browse-page-last", "toggle-scratchpad"] {
            let control = rect(key);
            assert!(
                control[0] >= footer[0] - 0.5
                    && control[0] + control[2] <= footer[0] + footer[2] + 0.5,
                "{key} must be on screen without scrolling: {control:?} / {footer:?}"
            );
            assert!(
                control[1] >= footer[1] - 0.5
                    && control[1] + control[3] <= footer[1] + footer[3] + 0.5,
                "{key} must share the footer row: {control:?} / {footer:?}"
            );
        }
    }

    #[test]
    fn compact_footer_overflow_reaches_page_size_auto_refresh_and_diagnostics() {
        let mut runtime = Runtime::new(
            browse_controls_one_filter(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let keys: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        for folded in [
            "page-size-trigger",
            "browse-auto-refresh",
            "status-bar-diagnostics",
        ] {
            assert!(
                !keys.iter().any(|key| key == folded),
                "{folded} belongs to the overflow menu at 900 px"
            );
        }
        let footer = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-status-footer"))
            .unwrap()
            .rect;
        let trigger = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-footer-overflow"))
            .expect("overflow trigger")
            .rect;
        assert!(
            trigger[0] >= footer[0] && trigger[0] + trigger[2] <= footer[0] + footer[2] + 0.5,
            "overflow trigger must stay on screen: {trigger:?} / {footer:?}"
        );
        let point = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.frame(1.0 / 60.0);
        let elements = runtime.elements();
        for label in [
            "Rows per page: 50",
            "Auto-refresh: 10 seconds",
            "Diagnostics",
        ] {
            assert!(
                elements
                    .iter()
                    .any(|element| element.text.as_deref() == Some(label)),
                "overflow menu offers {label}"
            );
        }
        let item = elements
            .iter()
            .find(|element| element.text.as_deref() == Some("Rows per page: 50"))
            .unwrap()
            .rect;
        let point = (item[0] + item[2] / 2.0, item[1] + item[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.browse.page_size_value(), 50);
        assert!(!runtime.state.browse_footer_overflow_open);

        runtime.state.loading = true;
        runtime.invalidate();
        runtime.frame(1.0 / 60.0);
        let trigger = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("browse-footer-overflow"))
            .expect("overflow trigger while loading")
            .rect;
        let point = (trigger[0] + trigger[2] / 2.0, trigger[1] + trigger[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.text.as_deref() == Some("Stop loading")),
            "a running page load stays stoppable from the overflow"
        );
    }

    #[test]
    fn mounted_filter_value_field_is_wide_and_sidebar_starts_at_360() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut runtime = Runtime::new(
                browse_controls_one_filter(),
                view,
                size,
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let rect = |rt: &Runtime<State>, key: &str| -> [f32; 4] {
                rt.elements()
                    .iter()
                    .find(|element| element.key.as_deref() == Some(key))
                    .unwrap_or_else(|| panic!("missing {key} at {size:?}"))
                    .rect
            };
            let id = runtime.state.filter_editor.rows[0].id;
            let value_key = format!("filter-value-{id}");
            let value = rect(&runtime, &value_key);
            assert!(value[2] >= 320.0, "value field at {size:?}: {value:?}");
            let viewport = rect(&runtime, &format!("filter-row-scroll-{id}"));
            assert!(viewport[0] >= 0.0 && viewport[0] + viewport[2] <= size.0 + 1.0);
            if value[0] + value[2] > viewport[0] + viewport[2] {
                runtime.wheel_xy(
                    viewport[0] + 10.0,
                    viewport[1] + viewport[3] / 2.0,
                    -(value[0] - viewport[0] - 10.0),
                    0.0,
                );
                runtime.frame(0.1);
                let visible = rect(&runtime, &value_key);
                assert!(
                    visible[0] >= viewport[0] - 0.5
                        && visible[0] + visible[2] <= viewport[0] + viewport[2] + 1.0,
                    "value field unreachable at {size:?}: {visible:?} / {viewport:?}"
                );
            }
            if size.0 >= 1280.0 {
                let sidebar = rect(&runtime, "start-sidebar");
                assert!(
                    (sidebar[2] - 360.0).abs() < 1.0,
                    "sidebar at {size:?}: {sidebar:?}"
                );
            }
        }
    }

    #[test]
    fn mounted_browse_filter_png_and_tree_fit_narrow_and_wide_windows() {
        use rune::tooling::{headless, Args};

        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            for filter_rows in [1usize, 3] {
                let state_factory: fn() -> State = if filter_rows == 1 {
                    browse_controls_one_filter
                } else {
                    browse_controls_three_filters
                };
                let mut runtime = Runtime::new(
                    state_factory(),
                    view,
                    (width as f32, height as f32),
                    Env::new(false, 1.0),
                );
                runtime.frame(0.0);
                let elements = runtime.elements();
                let footer = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("browse-status-footer"))
                    .expect("mounted footer")
                    .rect;
                let mut keys = vec![
                    "browse-actions-trigger",
                    "toggle-scratchpad",
                    "browse-page-previous",
                    "browse-page-next",
                    "status-bar-count",
                    "status-bar-exact-count",
                ];
                if width >= 1000 {
                    keys.push("browse-auto-refresh");
                    keys.push("page-size-trigger");
                } else {
                    keys.push("browse-footer-overflow");
                }
                assert!(footer[0] >= 260.0, "footer overlaps sidebar: {footer:?}");
                assert!(footer[3] <= 36.0, "footer must remain one row: {footer:?}");
                for key in keys {
                    // Scroll in both directions as needed; each control must be reachable
                    // within the viewport even when the window is narrow.
                    let item = runtime
                        .elements()
                        .into_iter()
                        .find(|element| element.key.as_deref() == Some(key))
                        .unwrap_or_else(|| panic!("missing {key} at {width}x{height}"));
                    let delta = if item.rect[0] < footer[0] {
                        footer[0] - item.rect[0] + 2.0
                    } else if item.rect[0] + item.rect[2] > footer[0] + footer[2] {
                        footer[0] + footer[2] - item.rect[0] - item.rect[2] - 2.0
                    } else {
                        0.0
                    };
                    if delta != 0.0 {
                        runtime.wheel_xy(footer[0] + 10.0, footer[1] + footer[3] / 2.0, delta, 0.0);
                        runtime.frame(0.0);
                    }
                    let item = runtime
                        .elements()
                        .into_iter()
                        .find(|element| element.key.as_deref() == Some(key))
                        .unwrap();
                    assert!(
                        item.rect[0] >= footer[0] - 1.0
                            && item.rect[0] + item.rect[2] <= footer[0] + footer[2] + 1.0,
                        "{key} unreachable horizontally: {:?} / {footer:?}",
                        item.rect
                    );
                    assert!(
                        item.rect[1] >= footer[1] - 1.0
                            && item.rect[1] + item.rect[3] <= footer[1] + footer[3] + 1.0,
                        "{key} clipped vertically from footer: {:?} / {footer:?}",
                        item.rect
                    );
                }
                let elements = runtime.elements();
                assert!(footer[1] + footer[3] <= height as f32 + 1.0);
                assert!(elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some("browse-grid")));
                assert!(elements
                    .iter()
                    .any(|element| element.key.as_deref() == Some("browse-grid-inspector")));
                let tree = elements
                    .iter()
                    .filter(|element| {
                        element.key.as_deref().is_some_and(|key| {
                            key.starts_with("browse-filter-editor")
                                || key.starts_with("filter-editor-")
                                || key.starts_with("filter-row-")
                                || key.starts_with("filter-column-")
                                || key.starts_with("filter-operator-")
                                || key.starts_with("filter-value-")
                                || key.starts_with("filter-second-value-")
                                || key.starts_with("filter-enabled-")
                                || key.starts_with("filter-remove-")
                                || key.starts_with("browse-footer-")
                                || key.starts_with("browse-copy-")
                                || key.starts_with("browse-export-")
                                || key.starts_with("browse-page-")
                                || key == "browse-auto-refresh"
                                || key.starts_with("status-footer-")
                        })
                    })
                    .map(|element| {
                        format!("{:?} {:?} {:?}", element.key, element.text, element.rect)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let artifact_dir = crate::visual_qa_workspace::capture_dir();
                std::fs::create_dir_all(&artifact_dir).unwrap();
                let suffix = format!("{width}x{height}-{filter_rows}filters");
                std::fs::write(
                    artifact_dir.join(format!("browse-controls-{suffix}.tree.txt")),
                    tree,
                )
                .unwrap();
                let path = artifact_dir.join(format!("browse-controls-{suffix}.png"));
                let spec = AppSpec::new(
                    "MyDBMS Rune Browse controls",
                    (width as f32, height as f32),
                    state_factory,
                    view,
                );
                let args = Args::parse_from(vec![
                    "rune".into(),
                    "--scale".into(),
                    "1".into(),
                    "--snap".into(),
                    path.to_string_lossy().into_owned(),
                    "--at".into(),
                    "0".into(),
                ]);
                headless(App::new(spec).windowless(), args);
                let png = std::fs::read(path).expect("mounted browse controls PNG");
                assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
                assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
                assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
            }
        }
    }

    #[test]
    fn mounted_timestamp_settings_png_and_tree_fit_narrow_and_wide_windows() {
        use rune::tooling::{headless, Args};

        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let state_factory = || {
                let mut state = State::default();
                fixture_settings_scene(&mut state);
                state
            };
            let mut runtime = Runtime::new(
                state_factory(),
                view,
                (width as f32, height as f32),
                Env::new(true, 1.0),
            );
            runtime.frame(0.0);
            let elements = runtime.elements();
            let tree = elements
                .iter()
                .filter(|element| {
                    element.key.as_deref().is_some_and(|key| {
                        key.starts_with("settings-panel")
                            || key.contains("timestamp")
                            || key.contains("default-timestamp")
                    }) || element
                        .text
                        .as_deref()
                        .is_some_and(|text| text.contains("timestamp") || text == "Relative")
                })
                .map(|element| format!("{:?} {:?} {:?}", element.key, element.text, element.rect))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                tree.contains("Relative"),
                "timestamp choice missing: {tree}"
            );
            let artifact_dir = std::env::temp_dir().join("mydbms-rune-timestamp-settings");
            std::fs::create_dir_all(&artifact_dir).unwrap();
            std::fs::write(
                artifact_dir.join(format!("tree-{width}x{height}.txt")),
                tree,
            )
            .unwrap();
            let path = artifact_dir.join(format!("settings-{width}x{height}.png"));
            let spec = AppSpec::new(
                "MyDBMS Rune timestamp settings",
                (width as f32, height as f32),
                state_factory,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            let png = std::fs::read(path).expect("mounted timestamp settings PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }

    #[test]
    fn installing_new_page_without_primary_key_clears_ordinal_selection() {
        let key = grid_table_key("profile", "database", "table");
        let first = no_primary_key_page("old row");
        let mut grid_state = grid::GridState::default();
        let first = grid::prepare_page(key.clone(), &first, None).unwrap();
        grid_state.install_page(first);
        let same_ordinal_id = grid_state.row_identity_at(0).unwrap().to_owned();
        grid_state.table_state_mut().select(same_ordinal_id.clone());
        assert!(grid_state.table_state().is_selected(&same_ordinal_id));

        let next_page = no_primary_key_page("different row");
        let next_page = grid::prepare_page(key.clone(), &next_page, None).unwrap();
        assert_eq!(
            grid_state.row_identity_at(0),
            Some(same_ordinal_id.as_str())
        );
        let column_id = grid_state.column_identity_at(0).unwrap().to_owned();
        grid_state
            .table_state_mut()
            .set_column_width(column_id, 260.0);
        install_grid_page(&mut grid_state, &key, true, next_page, false);

        assert_eq!(grid_state.table_state().selected_len(), 0);
        assert_eq!(grid_state.table_state().cursor(), None);
        assert_eq!(
            grid_state
                .table_state()
                .column_width(grid_state.column_identity_at(0).unwrap()),
            Some(260.0)
        );
    }

    #[test]
    fn fresh_primary_key_page_keeps_valid_selection_then_clears_stale_ids() {
        let key = grid_table_key("profile", "database", "table");
        let mut grid_state = grid::GridState::default();
        let first = primary_key_page(&[11, 29]);
        let first = grid::prepare_page(key.clone(), &first, None).unwrap();
        install_grid_page(&mut grid_state, &key, false, first, true);
        let selected = grid_state.row_identity_at(0).unwrap().to_owned();
        let column_id = grid_state.column_identity_at(0).unwrap().to_owned();
        grid_state.table_state_mut().select(selected.clone());
        grid_state
            .table_state_mut()
            .set_column_width(column_id, 240.0);

        let reordered = primary_key_page(&[29, 11]);
        let reordered = grid::prepare_page(key.clone(), &reordered, None).unwrap();
        install_grid_page(&mut grid_state, &key, true, reordered, true);
        assert!(grid_state.table_state().is_selected(&selected));
        assert_eq!(grid_state.table_state().cursor(), Some(selected.as_str()));
        assert_eq!(
            grid_state
                .table_state()
                .column_width(grid_state.column_identity_at(0).unwrap()),
            Some(240.0)
        );

        let removed = primary_key_page(&[29]);
        let removed = grid::prepare_page(key.clone(), &removed, None).unwrap();
        install_grid_page(&mut grid_state, &key, true, removed, true);
        assert_eq!(grid_state.table_state().selected_len(), 0);
        assert_eq!(grid_state.table_state().cursor(), None);
        assert_eq!(
            grid_state
                .table_state()
                .column_width(grid_state.column_identity_at(0).unwrap()),
            Some(240.0)
        );
    }

    fn click_browse_control(runtime: &mut Runtime<State>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing mounted element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn filter_loading_strip_keeps_the_grid_mounted_and_cancel_stops_it() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("filter-strip"));
        state.browse.filter_loading = true;
        let generation = state.page_generation;
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let keys: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(keys.iter().any(|key| key == "filter-loading-row"));
        assert!(keys.iter().any(|key| key == "filter-loading-progress"));
        assert!(keys.iter().any(|key| key == "filter-loading-cancel"));
        assert!(
            keys.iter().any(|key| key == "browse-grid"),
            "the grid stays mounted during a filter reload"
        );
        assert!(!keys.iter().any(|key| key == "browse-page-unavailable"));
        assert!(!keys.iter().any(|key| key == "browse-loading-indicator"));

        click_browse_control(&mut runtime, "filter-loading-cancel");
        assert!(!runtime.state.browse.filter_loading);
        assert!(runtime.state.page_generation > generation);
        // Tab panel motion can keep the previous frame mounted briefly; let
        // the transition settle before checking the strip is gone.
        for _ in 0..30 {
            runtime.frame(1.0 / 60.0);
        }
        let keys: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(!keys.iter().any(|key| key == "filter-loading-row"));
    }

    #[test]
    fn filter_apply_effect_uses_only_the_local_loading_flag() {
        // Enter in the filter value validates and dispatches this exact effect
        // (see filter_editor_view::apply_filters).
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("filter-enter"));
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        runtime
            .state
            .filter_editor_effect(filter_editor::FilterEditorEffect::Apply(vec![
                my_dbms_ffi::TableFilterInput {
                    column: "state".into(),
                    operator: my_dbms_ffi::TableFilterOperator::Equal,
                    value: Some("seed".into()),
                    second_value: None,
                },
            ]));
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.state.browse.filter_loading,
            "filter apply starts a local filter load"
        );
        assert!(
            !runtime.state.loading,
            "filter apply must not set the whole-page loading flag"
        );
        runtime.frame(0.0);
        let keys: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(keys.iter().any(|key| key == "filter-loading-progress"));
        assert!(keys.iter().any(|key| key == "browse-grid"));
        assert!(!keys.iter().any(|key| key == "browse-page-unavailable"));
    }

    #[test]
    fn reduced_motion_filter_loader_is_static_without_an_animated_strip() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.filter_loading = true;
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.set_system_reduced_motion(true);
        runtime.frame(0.0);
        let keys: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter_map(|element| element.key)
            .collect();
        assert!(keys
            .iter()
            .any(|key| key == "filter-loading-progress-static"));
        assert!(!keys.iter().any(|key| key == "filter-loading-progress"));
        assert!(keys.iter().any(|key| key == "filter-loading-cancel"));
    }

    #[test]
    fn slow_load_escape_appears_only_after_threshold_and_reloads_without_filters() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("slow-load-escape"));
        state.has_page = false;
        state.loading = true;
        state.table_load_elapsed_secs = 0;
        state.browse.filters = vec![my_dbms_ffi::TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("999".into()),
            second_value: None,
        }];
        state
            .filter_editor
            .install_applied(&state.grid.column_metadata(), &state.browse.filters);
        state.browse.sort = Some(my_dbms_ffi::TableSortInput {
            column: "created_at".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        });

        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("load-without-filters")),
            "escape must stay hidden below the elapsed threshold"
        );

        runtime.update(|state, _| state.table_load_elapsed_secs = SLOW_LOAD_ESCAPE_SECS);
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("load-without-filters")),
            "escape must appear once the load is slow"
        );
        assert!(elements.iter().any(|e| e
            .text
            .as_deref()
            .is_some_and(|t| t.contains("Still running after"))));
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-page-filters-label")
                    && e.text.as_deref() == Some("Filters applied to this load")),
            "the slow-load card must name the applied filters"
        );
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-page-filter-id")
                    && e.text
                        .as_deref()
                        .is_some_and(|t| t.contains("id") && t.contains("999"))),
            "the actual filter column and value must be visible"
        );
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-page-sort")
                    && e.text.as_deref().is_some_and(|t| t.contains("created_at"))),
            "the applied sort must be visible alongside the filter"
        );

        let generation = runtime.state.page_generation;
        click_browse_control(&mut runtime, "load-without-filters");
        assert!(
            runtime.state.page_generation > generation,
            "a new page was requested"
        );
        assert!(
            runtime.state.browse.filters.is_empty(),
            "filters were cleared"
        );
        assert!(
            runtime.state.filter_editor.applied.is_empty(),
            "applied filter drafts were cleared"
        );
        assert!(
            runtime.state.browse.sort.is_none(),
            "the database sort must be cleared too"
        );
        assert_eq!(runtime.state.browse.offset, 0);
    }

    #[test]
    fn retained_data_error_banner_retries_and_dismisses_without_dropping_the_page() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("retained-banner"));
        state.retained_data_error = Some("Stale page error".into());
        state.error = Some("Stale page error".into());
        state.status = "Browse failed".into();
        state.retained_page_status = Some("Fixture · synthetic rows only".into());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("retained-data-error-banner")));
        assert!(
            elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-grid")),
            "the retained snapshot stays mounted under the banner"
        );

        click_browse_control(&mut runtime, "retained-error-dismiss");
        runtime.frame(0.0);
        assert!(runtime.state.error.is_none());
        assert!(runtime.state.retained_data_error.is_none());
        assert_eq!(runtime.state.status, "Fixture · synthetic rows only");
        assert!(runtime.state.has_page);
        assert!(!runtime
            .elements()
            .iter()
            .any(|e| { e.key.as_deref() == Some("retained-data-error-banner") && !e.exiting }));
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.text.as_deref() == Some("Browse failed")),
            "the failed-load status must not stay in the footer after dismiss"
        );

        runtime.update(|state, _| {
            state.retained_data_error = Some("Stale page error".into());
            state.error = Some("Stale page error".into());
            state.status = "Browse failed".into();
            state.retained_page_status = Some("Fixture · synthetic rows only".into());
        });
        runtime.frame(0.0);
        let generation = runtime.state.page_generation;
        click_browse_control(&mut runtime, "retained-error-retry");
        assert!(
            runtime.state.page_generation > generation,
            "Retry re-requests the page"
        );
        assert!(runtime.state.error.is_none());
        assert!(runtime.state.retained_data_error.is_none());
        assert_ne!(
            runtime.state.status, "Browse failed",
            "Retry must clear the failed-load status before re-requesting"
        );
        assert!(runtime.state.has_page);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-grid")),
            "Retry keeps the retained page mounted"
        );
    }

    #[test]
    fn unrelated_browse_errors_do_not_create_a_retained_data_banner() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.retained_data_error = None;
        state.error = Some("Copy blocked: selected rows contain truncated values".into());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("retained-data-error-banner")),
            "a copy/export/SQL failure must not look like a stale page with Retry"
        );
        assert!(runtime.state.error.is_some());
    }

    #[test]
    fn browse_footer_reports_selection_filter_sort_and_freshness() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.filter_editor.add_row(&state.grid.column_metadata());
        state.browse.local_sort_enabled = true;
        state.grid.set_local_sort_enabled(true);
        state.browse.local_sort = Some(my_dbms_ffi::TableSortInput {
            column: "created_at".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        });
        state.page_loaded_at = Some(browse_refresh_host::monotonic_now());
        state.page_freshness_label = freshness_label_for(Duration::ZERO);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);

        let row_ids: Vec<_> = (0..2)
            .map(|i| runtime.state.grid.row_identity_at(i).unwrap().to_owned())
            .collect();
        let mut rows: Vec<_> = runtime
            .elements()
            .into_iter()
            .filter(|e| e.role == "row" && e.key.as_ref().is_some_and(|key| row_ids.contains(key)))
            .collect();
        rows.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
        assert_eq!(rows.len(), 2);
        let x = rows[0].rect[0] + 30.0;
        let y = rows[0].rect[1] + rows[0].rect[3] / 2.0;
        let end = rows[1].rect[1] + rows[1].rect[3] / 2.0;
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 60.0);
        runtime.physical_input(rune::PhysicalInput::Modifiers(rune::Mods {
            shift: true,
            ..Default::default()
        }));
        runtime.pointer_move(x, end);
        runtime.pointer_down(x, end);
        runtime.pointer_up(x, end);
        runtime.frame(1.0 / 60.0);
        runtime.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
        assert_eq!(runtime.state.grid.selected_row_indices().len(), 2);

        let elements = runtime.elements();
        let text_of = |key: &str| {
            elements
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .and_then(|e| e.text.as_deref())
                .unwrap_or_else(|| panic!("missing footer segment {key}"))
        };
        assert_eq!(text_of("browse-selection-count"), "2 selected");
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("status-bar-filter-chip")),
            "the status bar no longer renders a filter chip"
        );
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("status-bar-sort")),
            "the status bar no longer renders a sort chip"
        );
        assert!(
            !elements.iter().any(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|key| key.starts_with("status-bar"))
                    && e.text.as_deref().is_some_and(|text| {
                        let lower = text.to_ascii_lowercase();
                        lower.contains("filter") || lower.contains("sorted:")
                    })
            }),
            "no filter or sort text belongs in the status bar"
        );
        assert!(!text_of("status-bar-count").is_empty());
        assert!(
            !elements
                .iter()
                .any(|e| e.text.as_deref() == Some("Updated just now")),
            "just-now freshness is noise and must not be shown"
        );
        assert!(
            !elements
                .iter()
                .any(|e| e.key.as_deref() == Some("status-bar-freshness-ring")),
            "just-now freshness has no aging ring"
        );
    }

    #[test]
    fn empty_browse_page_footer_says_no_matching_rows() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let empty = grid::prepare_page(key.clone(), &primary_key_page(&[]), None).unwrap();
        state.grid.install_page(empty);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t == "No matching rows")));
    }

    #[test]
    fn empty_table_state_renders_only_for_loaded_empty_page() {
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let empty_page = || grid::prepare_page(key.clone(), &primary_key_page(&[]), None).unwrap();

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-empty-state")),
            "a populated page must not show the empty state"
        );

        runtime.update(|state, _| state.grid.install_page(empty_page()));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-empty-state")));
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("This table has no rows")));

        runtime.update(|state, _| state.loading = true);
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-empty-state")),
            "an in-flight reload must not show the empty state"
        );

        runtime.update(|state, _| {
            state.loading = false;
            state.error = Some("Retained error".into());
        });
        runtime.frame(0.0);
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-empty-state")),
            "an error takes precedence over the empty state"
        );
    }

    #[test]
    fn empty_browse_copy_names_the_cause() {
        assert_eq!(empty_browse_copy(0, 0).0, "This table has no rows");
        assert_eq!(empty_browse_copy(1, 0).0, "No rows match 1 filter");
        assert_eq!(empty_browse_copy(3, 0).0, "No rows match 3 filters");
        let (title, detail) = empty_browse_copy(0, 25);
        assert_eq!(title, "Nothing on this page");
        assert!(detail.contains("row 26"), "detail names the page start");
    }

    #[test]
    fn filtered_empty_page_shows_a_no_matching_rows_state_not_a_decode_error() {
        let key = grid_table_key("fixture-profile", "fixture_database", "fixture_events");
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.browse.filters = vec![my_dbms_ffi::TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("8244".into()),
            second_value: None,
        }];
        state
            .grid
            .install_page(grid::prepare_page(key.clone(), &primary_key_page(&[]), None).unwrap());
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let labels: Vec<_> = elements
            .iter()
            .filter_map(|element| element.text.as_deref())
            .collect();
        assert!(labels.contains(&"No rows match 1 filter"));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("browse-empty-state")));
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("browse-empty-state-clear-filters")),
            "a filtered empty page offers Clear filters"
        );
        assert!(!labels.contains(&"The table page could not be decoded"));
    }

    #[test]
    fn failed_pane_shows_both_retry_actions_and_retry_without_filters_reloads() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(isolated_test_engine("failed-pane-retry"));
        state.has_page = false;
        state.loading = false;
        state.error = Some("Connection reset".into());
        state.browse.filters = vec![my_dbms_ffi::TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("999".into()),
            second_value: None,
        }];
        state
            .filter_editor
            .install_applied(&state.grid.column_metadata(), &state.browse.filters);
        state.browse.sort = Some(my_dbms_ffi::TableSortInput {
            column: "created_at".into(),
            direction: my_dbms_ffi::TableSortDirection::Descending,
        });
        state.browse.offset = 25;

        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-page-state-title")
                && e.text.as_deref() == Some("Couldn't load table")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-page-retry")));
        assert!(elements
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-page-retry-without-filters")));

        let generation = runtime.state.page_generation;
        click_browse_control(&mut runtime, "browse-page-retry-without-filters");
        assert!(
            runtime.state.page_generation > generation,
            "Retry without filters requests a fresh page"
        );
        assert!(runtime.state.browse.filters.is_empty());
        assert!(runtime.state.filter_editor.applied.is_empty());
        assert!(
            runtime.state.browse.sort.is_none(),
            "Retry without filters must also drop the database sort"
        );
        assert_eq!(runtime.state.browse.offset, 0);
        assert!(runtime.state.error.is_none());
    }

    #[test]
    fn failed_pane_hides_retry_without_filters_when_there_is_nothing_to_clear() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.has_page = false;
        state.loading = false;
        state.error = Some("Connection reset".into());
        assert!(state.browse.filters.is_empty());
        assert!(state.browse.sort.is_none());

        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("browse-page-retry")));
        assert!(
            !runtime
                .elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-page-retry-without-filters")),
            "the escape is pointless without filters or a sort"
        );
    }
}

#[cfg(test)]
mod database_chooser_runtime_tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};

    fn chooser_state() -> State {
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-01".into());
        state.databases = vec!["tenant_01".into(), "tenant_02".into(), "tenant_03".into()];
        state.database = Some("tenant_01".into());
        state.database_select_open = true;
        state.database_search.focused = true;
        state.database_chooser_highlight = Some("tenant_01".into());
        tabs_host::initialize(&mut state, None);
        state
    }

    fn runtime(size: (f32, f32)) -> Runtime<State> {
        let mut runtime = Runtime::new(chooser_state(), view, size, Env::new(false, 1.0));
        runtime.frame(0.0);
        runtime
    }

    fn click(runtime: &mut Runtime<State>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing mounted chooser element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn key(runtime: &mut Runtime<State>, key: Key) {
        runtime.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn mounted_chooser_keeps_search_focus_previews_then_commits_into_table_search() {
        let mut runtime = runtime((900.0, 620.0));
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| { element.focused && element.path.contains("database-search") }),
            "the search field owns focus when the chooser opens"
        );

        let clipboard = rune::clipboard::memory();
        clipboard.set_text("existing clipboard value");
        runtime.use_clipboard(&clipboard);
        for character in "tenant_02".chars() {
            key(&mut runtime, Key::Text(character.to_string()));
        }
        key(&mut runtime, Key::Command('a'));
        key(&mut runtime, Key::Command('c'));
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("tenant_02")
        );

        let generation = runtime.state.page_generation;
        key(&mut runtime, Key::Down);
        assert_eq!(
            runtime.state.database_chooser_highlight.as_deref(),
            Some("tenant_02")
        );
        assert_eq!(runtime.state.database.as_deref(), Some("tenant_01"));
        assert_eq!(
            runtime.state.page_generation, generation,
            "preview movement performs no database or page work"
        );
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| { element.focused && element.path.contains("database-search") }),
            "arrow navigation leaves focus in search"
        );

        key(&mut runtime, Key::Enter);
        assert_eq!(runtime.state.database.as_deref(), Some("tenant_02"));
        assert!(!runtime.state.database_select_open);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.focused && element.path.contains("/table-search/")),
            "choosing a database lands focus in the table search: {:?}",
            runtime
                .elements()
                .into_iter()
                .filter(|element| element.focused)
                .map(|element| (element.key, element.role, element.path))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn mounted_chooser_escape_dismisses_without_committing_and_returns_focus() {
        let mut runtime = runtime((900.0, 620.0));
        key(&mut runtime, Key::Down);
        key(&mut runtime, Key::Escape);
        assert!(!runtime.state.database_select_open);
        assert_eq!(runtime.state.database.as_deref(), Some("tenant_01"));
        assert!(runtime.elements().iter().any(|element| {
            element.focused && element.key.as_deref() == Some("database-select-trigger")
        }));
    }

    #[test]
    fn mounted_chooser_pointer_row_commits_the_clicked_database() {
        let mut runtime = runtime((900.0, 620.0));
        click(&mut runtime, "database-row-1");
        assert_eq!(runtime.state.database.as_deref(), Some("tenant_02"));
        assert!(!runtime.state.database_select_open);
    }

    #[test]
    fn chooser_header_is_sentence_case_and_has_no_done_button() {
        let mut state = chooser_state();
        state.recent_databases = vec!["tenant_03".into()];
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        let elements = runtime.elements();
        let dialog = elements
            .iter()
            .find(|element| element.key.as_deref() == Some("database-chooser-dialog"))
            .expect("chooser dialog");
        assert_eq!(dialog.label.as_deref(), Some("Choose database"));
        assert!(elements
            .iter()
            .any(|element| element.text.as_deref() == Some("Choose database")));
        assert!(elements
            .iter()
            .any(|element| element.text.as_deref() == Some("Recently used")));
        assert!(elements
            .iter()
            .any(|element| element.text.as_deref() == Some("All databases")));
        assert!(!elements
            .iter()
            .any(|element| element.text.as_deref() == Some("Choose Database")));
        assert!(
            !elements
                .iter()
                .any(|element| element.key.as_deref() == Some("database-chooser-done")),
            "Enter or a click chooses; a Done button would be a second way"
        );
    }

    #[test]
    fn command_shift_o_opens_the_chooser() {
        let mut state = connections::fixture_state();
        state.profile = Some("fixture-profile-01".into());
        state.databases = vec!["tenant_01".into()];
        tabs_host::initialize(&mut state, None);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        let mut event = KeyEvent {
            key: Key::Command('o'),
            mods: Default::default(),
        };
        event.mods.cmd = true;
        event.mods.shift = true;
        runtime.key(event);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.database_select_open);
        assert!(runtime.state.database_search.focused);
    }

    #[test]
    fn mounted_chooser_shows_loading_and_retryable_catalog_failure() {
        let mut state = chooser_state();
        state.database_catalog_loading = true;
        state.databases.clear();
        let mut loading = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        loading.frame(0.0);
        assert!(loading
            .accessibility_json()
            .to_string()
            .contains("Loading databases"));
        assert!(!loading
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("database-row-0") }));

        let mut state = chooser_state();
        state.database_catalog_error = Some("Catalog request failed".into());
        let mut failed = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        failed.frame(0.0);
        assert!(failed
            .accessibility_json()
            .to_string()
            .contains("Catalog request failed"));
        assert!(failed
            .elements()
            .iter()
            .any(|element| { element.key.as_deref() == Some("database-chooser-reload") }));
        click(&mut failed, "database-chooser-reload");
        assert_eq!(
            failed.state.database_catalog_error.as_deref(),
            Some("Database catalog unavailable: engine is not ready.")
        );
    }

    #[test]
    fn mounted_chooser_reload_is_an_explicit_catalog_refresh_action() {
        let mut runtime = runtime((900.0, 620.0));
        let generation = runtime.state.database_catalog_generation;
        click(&mut runtime, "database-chooser-reload");
        assert_ne!(runtime.state.database_catalog_generation, generation);
        assert_eq!(
            runtime.state.database_catalog_error.as_deref(),
            Some("Database catalog unavailable: engine is not ready.")
        );
    }

    #[test]
    fn stale_database_catalog_completion_cannot_replace_a_switched_profile() {
        let mut state = chooser_state();
        let generation = state.database_catalog_generation;
        state.profile = Some("another-profile".into());
        state.database_catalog_loading = true;
        complete_database_catalog_load(
            &mut state,
            "fixture-profile-01",
            generation,
            Ok(vec!["stale_tenant".into()]),
            vec![],
        );
        assert_eq!(state.databases, vec!["tenant_01", "tenant_02", "tenant_03"]);
        assert!(state.database_catalog_loading);
    }

    #[test]
    fn mounted_chooser_orders_profile_recents_before_catalog_and_promotes_pointer_choice() {
        let mut state = chooser_state();
        state.recent_databases = vec!["tenant_03".into(), "retired_tenant".into()];
        state.database_chooser_highlight = Some("tenant_03".into());
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(false, 1.0));
        runtime.frame(0.0);

        let elements = runtime.elements();
        let row_y = |key: &str| {
            elements
                .iter()
                .find(|element| element.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing mounted chooser element {key}"))
                .rect[1]
        };
        assert!(row_y("database-row-0") < row_y("database-row-1"));
        assert!(row_y("database-row-1") < row_y("database-row-2"));
        assert!(row_y("database-row-2") < row_y("database-row-3"));

        click(&mut runtime, "database-row-1");
        assert_eq!(runtime.state.database.as_deref(), Some("retired_tenant"));
        assert_eq!(
            runtime.state.recent_databases.first().map(String::as_str),
            Some("retired_tenant")
        );
    }

    #[test]
    fn mounted_chooser_png_and_accessibility_tree_fit_reference_sizes() {
        use rune::tooling::{headless, Args};

        let artifact_dir = crate::visual_qa_workspace::capture_dir();
        std::fs::create_dir_all(&artifact_dir).unwrap();
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut mounted = Runtime::new(
                chooser_state(),
                view,
                (width as f32, height as f32),
                Env::new(false, 1.0),
            );
            mounted.frame(0.0);
            let json = mounted.accessibility_json();
            assert!(json.to_string().contains("Choose database"));
            assert!(json.to_string().contains("Search databases"));
            assert!(json.to_string().contains("tenant_02"));
            std::fs::write(
                artifact_dir.join(format!("database-chooser-{width}x{height}.tree.json")),
                serde_json::to_vec_pretty(&json).unwrap(),
            )
            .unwrap();

            let path = artifact_dir.join(format!("database-chooser-{width}x{height}.png"));
            let spec = AppSpec::new(
                "MyDBMS Rune Database Chooser",
                (width as f32, height as f32),
                chooser_state,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                path.to_string_lossy().into_owned(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            let png = std::fs::read(path).expect("mounted database chooser PNG");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod escape_routing_runtime_tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};

    fn mounted(state: State) -> Runtime<State> {
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime
    }

    fn press_escape(runtime: &mut Runtime<State>) {
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    fn press_key(runtime: &mut Runtime<State>, key: Key) {
        runtime.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    fn click(runtime: &mut Runtime<State>, key: &str) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing mounted element {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn running_query_scene() -> State {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let context = query::QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let outcome = state.query_model.controller.prepare_with_outcome(
            &context,
            "SELECT 1",
            0,
            query::StatementSelection::Current,
            100,
        );
        assert!(matches!(outcome, query::RunOutcome::Dispatched(_)));
        state
    }

    fn click_grid(runtime: &mut Runtime<State>, key: &str) {
        click(runtime, key);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.focused && element.key.as_deref() == Some(key)),
            "{key} must own the keyboard after a press"
        );
    }

    #[test]
    fn cancel_query_chords_work_from_the_results_grid() {
        for event in [
            KeyEvent {
                key: Key::Command('.'),
                mods: rune::Mods {
                    cmd: true,
                    ..Default::default()
                },
            },
            KeyEvent {
                key: Key::Escape,
                mods: Default::default(),
            },
        ] {
            let mut runtime = mounted(running_query_scene());
            click_grid(&mut runtime, "query-grid");

            runtime.key(event);
            runtime.frame(1.0 / 60.0);

            assert!(
                matches!(
                    runtime.state.query_model.controller.state(),
                    query::QueryConsoleState::Cancelled { .. }
                ),
                "the chord must leave Running"
            );
            assert!(runtime
                .state
                .query_model
                .message
                .starts_with("Stop requested"));
        }
    }

    #[test]
    fn mounted_escape_closes_only_the_top_scratchpad_layer() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.scratchpad_open = true;
        let mut runtime = mounted(state);

        press_escape(&mut runtime);

        assert!(!runtime.state.scratchpad_open);
        assert!(runtime.state.inspector.is_some());
    }

    #[test]
    fn mounted_escape_closes_the_sql_results_inspector() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        runtime.update(|state, _| {
            query::query_view::inspect_query_row::<State>(state, 0, &mut Tx::default());
        });
        runtime.frame(0.1);
        assert!(runtime.state.query_inspector.is_some());

        press_escape(&mut runtime);

        assert!(runtime.state.query_inspector.is_none());
        assert!(runtime.state.query_inspector_filter.text.is_empty());
    }

    #[test]
    fn mounted_focused_search_escape_clears_the_field_before_any_panel() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.table_search.replace_text("invoice");
        let mut runtime = mounted(state);
        click(&mut runtime, "table-search");
        assert!(runtime.elements().iter().any(|element| element.focused));

        press_escape(&mut runtime);

        assert!(runtime.state.table_search.text.is_empty());
        assert_eq!(runtime.state.table_sidebar_highlight, None);
        assert!(
            runtime.state.inspector.is_some(),
            "the search field's own clear never closes a panel behind it"
        );

        press_escape(&mut runtime);

        assert_eq!(focused_keys(&runtime), vec!["browse-grid".to_string()]);
        assert!(runtime.state.inspector.is_some());

        // Same contract with the scratchpad open instead of the inspector.
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.scratchpad_open = true;
        state.table_search.replace_text("invoice");
        let mut runtime = mounted(state);
        click(&mut runtime, "table-search");

        press_escape(&mut runtime);

        assert!(runtime.state.table_search.text.is_empty());
        assert!(runtime.state.scratchpad_open);

        press_escape(&mut runtime);

        assert_eq!(focused_keys(&runtime), vec!["browse-grid".to_string()]);
        assert!(runtime.state.scratchpad_open);
    }

    #[test]
    fn mounted_find_and_row_detail_filters_route_escape_before_text_editing() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.grid_find_text.replace_text("invoice");
        state.grid.set_find_query("invoice".into());
        let mut runtime = mounted(state);
        click(&mut runtime, "browse-find-toggle");
        click(&mut runtime, "browse-grid-find");
        press_escape(&mut runtime);
        assert!(runtime.state.grid_find_text.text.is_empty());
        assert!(runtime.state.grid.find_query().is_empty());

        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.inspector_filter.replace_text("id");
        let mut runtime = mounted(state);
        click(&mut runtime, "row-inspector-filter");
        press_escape(&mut runtime);
        assert!(runtime.state.inspector_filter.text.is_empty());
        assert!(runtime.state.inspector.is_some());
        press_escape(&mut runtime);
        assert!(runtime.state.inspector.is_none());
    }

    #[test]
    fn escape_from_inspector_returns_focus_to_grid() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "row-inspector-filter");
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.focused && e.role == "textbox"));

        // First Escape clears the inspector filter, the second closes the panel.
        press_escape(&mut runtime);
        press_escape(&mut runtime);

        assert!(runtime.state.inspector.is_none());
        let focused: Vec<String> = runtime
            .elements()
            .into_iter()
            .filter(|element| element.focused)
            .map(|element| format!("{:?}:{}", element.key, element.role))
            .collect();
        assert_eq!(focused, vec!["Some(\"browse-grid\"):grid".to_string()]);
    }

    #[test]
    fn choosing_a_table_clears_the_sidebar_search() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.table_search.replace_text("audit".to_owned());
        state.table_sidebar_highlight = Some("audit_log".into());

        choose_table(&mut state, "fixture_events".into(), false);

        assert!(state.table_search.text.is_empty());
        assert_eq!(state.table_sidebar_highlight, None);
    }

    #[test]
    fn option_click_filters_by_cell_value() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = mounted(state);
        let column = runtime
            .state
            .grid
            .column_identity_at(1)
            .expect("event column")
            .to_owned();
        let column_name = runtime.state.grid.column_metadata()[1].name.clone();
        let value = runtime
            .state
            .grid
            .raw_cell_value(0, 1)
            .expect("first row value")
            .to_owned();
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell" && element.path.contains(&column))
            .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
            .expect("mounted cell");
        let point = (cell.rect[0] + 20.0, cell.rect[1] + cell.rect[3] / 2.0);

        runtime.physical_input(rune::PhysicalInput::Modifiers(rune::Mods {
            alt: true,
            ..Default::default()
        }));
        runtime.pointer_move(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 120.0);
        runtime.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));

        assert_eq!(runtime.state.browse.filters.len(), 1);
        let filter = &runtime.state.browse.filters[0];
        assert_eq!(filter.column, column_name);
        assert_eq!(filter.operator, TableFilterOperator::Equal);
        assert_eq!(filter.value.as_deref(), Some(value.as_str()));
    }

    fn focused_keys(runtime: &Runtime<State>) -> Vec<String> {
        runtime
            .elements()
            .into_iter()
            .filter(|element| element.focused)
            .filter_map(|element| element.key)
            .collect()
    }

    #[test]
    fn route_shortcut_moves_focus_to_the_destination_surface() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "sql-editor");
        assert_eq!(focused_keys(&runtime), vec!["sql-editor".to_string()]);

        let route_key = |key: char| KeyEvent {
            key: Key::Command(key),
            mods: rune::Mods {
                cmd: true,
                alt: true,
                ..Default::default()
            },
        };
        runtime.key(route_key('1'));
        runtime.frame(1.0 / 60.0);
        assert_eq!(focused_keys(&runtime), vec!["browse-grid".to_string()]);

        runtime.key(route_key('2'));
        runtime.frame(1.0 / 60.0);
        assert_eq!(focused_keys(&runtime), vec!["sql-editor".to_string()]);
    }

    #[test]
    fn overview_route_focuses_its_first_control() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = mounted(state);
        runtime.key(KeyEvent {
            key: Key::Command('3'),
            mods: rune::Mods {
                cmd: true,
                alt: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .expect("Overview focuses a control");
        assert!(
            focused.path.contains("refresh-table-overview"),
            "Overview focuses its first control: {focused:?}"
        );
    }

    #[test]
    fn closing_the_command_palette_returns_focus_to_the_tab_strip() {
        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        let mut runtime = mounted(state);
        runtime.key(KeyEvent {
            key: Key::Command('k'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.focused && element.path.contains("command-palette")),
            "the palette search owns focus"
        );
        press_escape(&mut runtime);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .expect("the tab strip takes focus back");
        assert!(
            focused.path.contains("context-tab-strip"),
            "closing the palette returns focus to the tab strip: {focused:?}"
        );
    }

    #[test]
    fn console_chords_work_from_the_toolbar_too() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "query-format");
        let before = runtime.state.query_model.editor.text.clone();

        runtime.key(KeyEvent {
            key: Key::Command(']'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_ne!(
            runtime.state.query_model.editor.text, before,
            "Cmd-] indents from the toolbar"
        );

        runtime.key(KeyEvent {
            key: Key::Text("g".into()),
            mods: rune::Mods {
                ctrl: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            runtime.state.query_model.goto_line.focused,
            "Ctrl-G reaches the console from the toolbar"
        );
    }

    #[test]
    fn shift_command_c_copies_the_current_view_sql_from_the_grid() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.engine = Some(crate::tests::isolated_test_engine("copy-query-chord"));
        state.displayed_browse_request = Some(DisplayedBrowseRequest {
            context: SelectedExportContext::capture(&state),
            input: TableBrowseInput {
                offset: 0,
                page_size: BrowsePageSize::TwentyFive,
                sort: None,
                filters: Vec::new(),
                default_sort: None,
            },
        });
        let mut runtime = mounted(state);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        click(&mut runtime, "browse-grid");
        runtime.key(KeyEvent {
            key: Key::Command('c'),
            mods: rune::Mods {
                cmd: true,
                shift: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        let sql = clipboard
            .text()
            .expect("current-view SQL copied")
            .to_string();
        assert!(sql.contains("SELECT"), "{sql}");
        assert!(sql.contains("fixture_events"), "{sql}");
    }

    #[test]
    fn settings_route_focuses_its_first_control() {
        let mut state = State::default();
        tabs_host::initialize(&mut state, None);
        let mut runtime = mounted(state);
        click(&mut runtime, "route-settings");
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .expect("Settings focuses a control");
        assert!(
            focused.path.contains("theme-mode-segmented"),
            "Settings focuses its first control: {focused:?}"
        );
    }

    #[test]
    fn new_and_duplicated_tabs_focus_their_surface() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let mut runtime = mounted(state);
        let command = |key| KeyEvent {
            key: Key::Command(key),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        };
        runtime.key(command('d'));
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            focused_keys(&runtime),
            vec!["browse-grid".to_string()],
            "a duplicated tab focuses its grid"
        );
        runtime.key(command('t'));
        runtime.frame(1.0 / 60.0);
        let focused = focused_keys(&runtime);
        assert!(
            focused
                .first()
                .is_some_and(|key| key.starts_with("connection-profile")),
            "a blank tab focuses its connection list: {focused:?}"
        );
    }

    #[test]
    fn opening_the_cell_editor_focuses_its_primary_field() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        cell_host::open(&mut state, 0, 0);
        let runtime = mounted(state);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .expect("the cell editor focuses a field");
        assert!(
            focused.path.contains("cell-editor"),
            "focus lands in the editor: {focused:?}"
        );
        assert!(
            focused.path.contains("cell-editor-text"),
            "the value field is primary: {focused:?}"
        );
    }

    #[test]
    fn opening_the_profile_editor_focuses_its_primary_field() {
        let mut state = State::default();
        fixture_profile_editor_scene(&mut state);
        let runtime = mounted(state);
        let focused = runtime
            .elements()
            .into_iter()
            .find(|element| element.focused)
            .expect("the profile editor focuses a field");
        assert_eq!(
            focused.role, "textbox",
            "the first form field is primary: {focused:?}"
        );
        assert!(
            focused.path.contains("profile-editor"),
            "focus lands in the editor: {focused:?}"
        );
    }

    #[test]
    fn cancelling_the_discard_confirmation_keeps_the_dirty_tab() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "sql-editor");
        let before = runtime.state.tabs.as_ref().unwrap().tabs().len();

        press_key(&mut runtime, Key::Command('w'));

        assert!(runtime.state.pending_tab_close.is_some());
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.key.as_deref() == Some("tab-close-modal-content")),
            "the discard confirmation is mounted"
        );
        assert_eq!(runtime.state.tabs.as_ref().unwrap().tabs().len(), before);

        click(&mut runtime, "tab-close-cancel");

        assert!(runtime.state.pending_tab_close.is_none());
        assert_eq!(
            runtime.state.tabs.as_ref().unwrap().tabs().len(),
            before,
            "cancelling keeps the tab"
        );
    }

    #[test]
    fn switching_tabs_moves_focus_to_the_destination_surface() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        // The fixture installs a page directly; record the request that produced
        // it so the Browse page is retained when the tab is left.
        state.displayed_browse_request = Some(DisplayedBrowseRequest {
            context: SelectedExportContext::capture(&state),
            input: TableBrowseInput {
                offset: 0,
                page_size: BrowsePageSize::TwentyFive,
                sort: None,
                filters: Vec::new(),
                default_sort: None,
            },
        });
        // A second tab on the SQL route, leaving the first tab's Browse page
        // retained so switching back can reinstall the grid.
        tabs_host::add(&mut state);
        state.tabs.as_mut().unwrap().active_mut().route = "sql".into();
        state.route = Route::Sql;
        let mut runtime = mounted(state);

        click(&mut runtime, "sql-editor");
        assert_eq!(focused_keys(&runtime), vec!["sql-editor".to_string()]);

        press_key(&mut runtime, Key::Command('1'));
        assert_eq!(
            focused_keys(&runtime),
            vec!["browse-grid".to_string()],
            "switching to a Browse tab focuses its grid"
        );

        press_key(&mut runtime, Key::Command('2'));
        assert_eq!(
            focused_keys(&runtime),
            vec!["sql-editor".to_string()],
            "switching back focuses the SQL editor"
        );
    }

    #[test]
    fn escape_from_find_returns_focus_to_grid() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "browse-find-toggle");
        click(&mut runtime, "browse-grid-find");
        assert!(runtime.state.grid_find_text.focused);

        press_escape(&mut runtime);

        assert!(!runtime.state.grid_find_visible);
        assert_eq!(focused_keys(&runtime), vec!["browse-grid".to_string()]);

        // The SQL results find restores the SQL results grid, never nothing.
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "query-find-toggle");
        click(&mut runtime, "query-grid-find");
        assert!(runtime.state.query_find_text.focused);

        press_escape(&mut runtime);

        assert!(!runtime.state.query_find_visible);
        assert_eq!(focused_keys(&runtime), vec!["query-grid".to_string()]);
    }

    #[test]
    fn closing_find_with_its_toggle_returns_focus_to_the_grid() {
        for (scene, toggle, find, grid) in [
            (
                fixture_grid_scene as fn(&mut State),
                "browse-find-toggle",
                "browse-grid-find",
                "browse-grid",
            ),
            (
                fixture_sql_scene as fn(&mut State),
                "query-find-toggle",
                "query-grid-find",
                "query-grid",
            ),
        ] {
            let mut state = State::default();
            scene(&mut state);
            let mut runtime = mounted(state);
            click(&mut runtime, toggle);
            click(&mut runtime, find);
            assert!(
                runtime
                    .elements()
                    .iter()
                    .any(|element| element.focused && element.path.contains(find)),
                "{find} must own the keyboard"
            );

            click(&mut runtime, toggle);

            assert_eq!(
                focused_keys(&runtime),
                vec![grid.to_string()],
                "{toggle} must hand focus back to {grid}"
            );
        }
    }

    #[test]
    fn escape_from_filter_editor_releases_focus_and_keeps_the_editor() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.filter_editor_expanded = true;
        let mut runtime = mounted(state);
        let id = runtime.state.filter_editor.rows[0].id;
        click(&mut runtime, &format!("filter-value-{id}"));
        for (index, ch) in "invoice".chars().enumerate() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Default::default(),
            });
            runtime.frame((index + 1) as f64 / 60.0);
        }
        assert_eq!(
            runtime.state.filter_editor.row(id).unwrap().value_edit.text,
            "invoice"
        );

        press_escape(&mut runtime);

        assert!(
            runtime
                .state
                .filter_editor
                .row(id)
                .unwrap()
                .value_edit
                .text
                .is_empty(),
            "the first Escape clears the value"
        );
        assert!(
            runtime.state.filter_editor_expanded,
            "the filter editor stays mounted"
        );
        assert!(
            runtime.elements().iter().any(|element| element.focused),
            "the field keeps focus until it is empty"
        );

        press_escape(&mut runtime);

        assert_eq!(focused_keys(&runtime), vec!["browse-grid".to_string()]);
        assert!(runtime.state.filter_editor_expanded);
    }

    #[test]
    fn escape_from_goto_line_clears_then_returns_to_the_editor() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "query-goto-line");
        for (index, ch) in "12".chars().enumerate() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Default::default(),
            });
            runtime.frame((index + 1) as f64 / 60.0);
        }
        assert_eq!(runtime.state.query_model.goto_line.text, "12");

        press_escape(&mut runtime);

        assert!(runtime.state.query_model.goto_line.text.is_empty());
        assert!(
            runtime
                .elements()
                .iter()
                .any(|element| element.focused && element.path.contains("query-goto-line")),
            "an emptied field keeps focus until the next Escape"
        );

        press_escape(&mut runtime);

        assert_eq!(focused_keys(&runtime), vec!["sql-editor".to_string()]);
    }

    #[test]
    fn mounted_empty_focused_find_escape_closes_find_not_row_detail() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        assert!(state.inspector.is_some());
        let mut runtime = mounted(state);
        click(&mut runtime, "browse-find-toggle");
        click(&mut runtime, "browse-grid-find");
        assert!(runtime.state.grid_find_text.focused);
        assert!(runtime.state.grid_find_text.text.is_empty());

        press_escape(&mut runtime);

        assert!(!runtime.state.grid_find_visible);
        assert!(runtime.state.grid_find_text.text.is_empty());
        assert!(runtime.state.inspector.is_some());
    }

    #[test]
    fn mounted_inspector_arrows_walk_rows_and_move_grid_selection() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = mounted(state);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);

        // Arrows walk rows only while the panel (or grid) owns focus; put a
        // panel control there first. Nothing focused no longer claims them.
        click(&mut runtime, "row-inspector-footer-walk-previous");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 1);

        press_key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);
        assert_eq!(runtime.state.grid.selected_row_indices(), [2]);
        press_key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 3);
        assert_eq!(runtime.state.grid.selected_row_indices(), [3]);
        press_key(&mut runtime, Key::Up);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);
        assert_eq!(runtime.state.grid.selected_row_indices(), [2]);

        for _ in 0..8 {
            press_key(&mut runtime, Key::Up);
        }
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 0);
        // The focused walk button disables at the first row; focus the live
        // "next" one before the clamp run.
        click(&mut runtime, "row-inspector-walk-next");
        for _ in 0..20 {
            press_key(&mut runtime, Key::Down);
        }
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 11);
    }

    #[test]
    fn mounted_inspector_walk_buttons_move_the_same_way_as_the_arrows() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = mounted(state);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);

        click(&mut runtime, "row-inspector-walk-next");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 3);
        assert_eq!(runtime.state.grid.selected_row_indices(), [3]);

        click(&mut runtime, "row-inspector-walk-previous");
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);
        assert_eq!(runtime.state.grid.selected_row_indices(), [2]);
    }

    #[test]
    fn mounted_inspector_header_is_icon_only_and_orders_walk_copy_close() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let runtime = mounted(state);
        let elements = runtime.elements();
        let keyed = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key));
        let header = keyed("row-inspector-header").expect("header");
        assert!(
            keyed("row-inspector-header-table").is_none(),
            "the table name is no longer shown"
        );
        assert!(
            keyed("row-inspector-header-row").is_none(),
            "the row number is no longer shown"
        );
        assert_eq!(
            elements
                .iter()
                .filter(|e| (e.rect[1] - header.rect[1]).abs() <= 2.0 && e.role == "text")
                .count(),
            0,
            "the header is icon-only"
        );

        let up = keyed("row-inspector-walk-previous").expect("previous");
        let down = keyed("row-inspector-walk-next").expect("next");
        let copy = elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Copy JSON"))
            .expect("copy");
        let close = elements
            .iter()
            .find(|e| e.label.as_deref() == Some("Close"))
            .expect("close");
        for control in [up, down, copy, close] {
            assert!(
                control.rect[0] >= header.rect[0]
                    && control.rect[0] + control.rect[2] <= header.rect[0] + header.rect[2] + 0.5,
                "{:?} leaves the header: {:?} vs {:?}",
                control.label,
                control.rect,
                header.rect
            );
            assert!(
                (control.rect[1] + control.rect[3] / 2.0 - (header.rect[1] + header.rect[3] / 2.0))
                    .abs()
                    <= 2.0,
                "{:?} is not on the header row",
                control.label
            );
        }
        assert!(up.rect[0] < down.rect[0]);
        assert!(down.rect[0] < copy.rect[0]);
        assert!(copy.rect[0] < close.rect[0]);
    }

    #[test]
    fn mounted_inspector_walk_keeps_one_scroll_viewport_for_every_row() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = mounted(state);
        let scroll_key = |runtime: &Runtime<State>| {
            runtime
                .elements()
                .into_iter()
                .find(|element| {
                    element
                        .key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("row-inspector-fields-scroll-"))
                })
                .and_then(|element| element.key)
                .expect("inspector field viewport")
        };
        let initial = scroll_key(&runtime);
        for step in [Key::Down, Key::Down, Key::Up] {
            press_key(&mut runtime, step);
            assert_eq!(
                scroll_key(&runtime),
                initial,
                "an arrow walk must reuse the same scroll viewport"
            );
        }
        click(&mut runtime, "row-inspector-walk-next");
        assert_eq!(
            scroll_key(&runtime),
            initial,
            "the next-row button keeps the scroll viewport"
        );
        click(&mut runtime, "row-inspector-walk-previous");
        assert_eq!(
            scroll_key(&runtime),
            initial,
            "the previous-row button keeps the scroll viewport"
        );

        runtime.update(|state, _| state.inspector_filter = TextEdit::new("payload".to_owned()));
        runtime.frame(0.5);
        assert_ne!(
            scroll_key(&runtime),
            initial,
            "a filter change starts a fresh viewport at the top"
        );
    }

    fn press_command(runtime: &mut Runtime<State>, key: Key, shift: bool) {
        runtime.key(KeyEvent {
            key,
            mods: rune::Mods {
                cmd: true,
                shift,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn mounted_browse_find_steps_with_cmd_g_and_shift_cmd_g() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.grid_find_visible = true;
        state.grid_find_text = TextEdit::new("invoice");
        state.grid_find_text.focused = true;
        state.grid.set_find_query("invoice".into());
        let mut runtime = mounted(state);
        let count = runtime.state.grid.find_count();
        assert!(count > 2, "the fixture has several invoice cells");
        assert_eq!(runtime.state.grid.find_count_text(), format!("1 / {count}"));

        press_command(&mut runtime, Key::Command('g'), false);
        assert_eq!(runtime.state.grid.find_count_text(), format!("2 / {count}"));
        press_command(&mut runtime, Key::Command('g'), false);
        assert_eq!(runtime.state.grid.find_count_text(), format!("3 / {count}"));
        press_command(&mut runtime, Key::Command('g'), true);
        assert_eq!(runtime.state.grid.find_count_text(), format!("2 / {count}"));
    }

    #[test]
    fn mounted_query_find_steps_with_cmd_g_but_not_from_the_sql_editor() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let page = e2e_harness::page(&["alpha", "beta"], 0, 25, false);
        state
            .query_grid
            .install_page(grid::prepare_page("query-find", &page, None).expect("query find page"));
        state.query_grid.set_find_query("a".into());
        state.query_find_visible = true;
        state.query_find_text = TextEdit::new("a");
        state.query_find_text.focused = true;
        state.query_model.editor.focused = false;
        let mut runtime = mounted(state);
        assert_eq!(runtime.state.query_grid.find_count(), 2);

        press_command(&mut runtime, Key::Command('g'), false);
        assert_eq!(runtime.state.query_grid.find_count_text(), "2 / 2");
        press_command(&mut runtime, Key::Command('g'), true);
        assert_eq!(runtime.state.query_grid.find_count_text(), "1 / 2");

        // The SQL editor owns Cmd-G while it is focused.
        runtime.update(|state, _| {
            state.query_find_text.focused = false;
            state.query_model.editor.focused = true;
        });
        runtime.frame(1.0 / 60.0);
        let before = runtime.state.query_grid.find_count_text();
        press_command(&mut runtime, Key::Command('g'), false);
        assert_eq!(runtime.state.query_grid.find_count_text(), before);
    }

    #[test]
    fn mounted_inspector_arrows_yield_to_find_search_and_modals() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        let mut runtime = mounted(state);
        click(&mut runtime, "browse-find-toggle");
        click(&mut runtime, "browse-grid-find");
        assert!(runtime.state.grid_find_text.focused);
        press_key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);

        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.table_search.replace_text("invoice");
        let mut runtime = mounted(state);
        click(&mut runtime, "table-search");
        press_key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);

        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.palette_open = true;
        let mut runtime = mounted(state);
        press_key(&mut runtime, Key::Down);
        assert_eq!(runtime.state.inspector.as_ref().unwrap().row_index, 2);
    }

    #[test]
    fn mounted_command_f_then_escape_clears_find_focus() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = mounted(state);
        runtime.key(KeyEvent {
            key: Key::Command('f'),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.grid_find_visible);
        assert!(runtime.state.grid_find_text.focused);

        press_escape(&mut runtime);

        assert!(!runtime.state.grid_find_visible);
        assert!(!runtime.state.grid_find_text.focused);
        assert!(!runtime
            .elements()
            .iter()
            .any(|element| element.label.as_deref() == Some("Find on page") && element.focused));
    }

    #[test]
    fn mounted_modal_escape_cancels_write_confirmation_before_closing_editor() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut editor = cell_editor_view::CellEditorModel::new(
            None,
            cell_editor::CellValue::Text("draft".into()),
            false,
            true,
        );
        editor.confirmation = Some(cell_editor::PendingCellUpdate {
            token: 7,
            sql: "UPDATE demo SET value = 'draft'".into(),
        });
        state.cell_editor = Some(editor);
        let mut runtime = mounted(state);

        press_escape(&mut runtime);

        let editor = runtime
            .state
            .cell_editor
            .as_ref()
            .expect("modal stays open");
        assert!(editor.confirmation.is_none());

        press_escape(&mut runtime);

        assert!(runtime.state.cell_editor.is_none());
    }
}

#[cfg(all(test, debug_assertions))]
mod sql_completion_runtime_tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};

    fn completion_scene() -> State {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.query_model.editor = TextEdit::new("SELECT us");
        state.query_model.completion.items = vec![
            my_dbms_ffi::SqlCompletionRecord {
                kind: my_dbms_ffi::SqlCompletionKind::Table,
                label: "users".into(),
                detail: "table".into(),
            },
            my_dbms_ffi::SqlCompletionRecord {
                kind: my_dbms_ffi::SqlCompletionKind::Column,
                label: "username".into(),
                detail: "VARCHAR".into(),
            },
        ];
        state.query_model.completion.visible = true;
        state
    }

    #[test]
    fn central_escape_dismisses_only_visible_sql_completion_before_scratchpad() {
        let mut state = completion_scene();
        state.scratchpad_open = true;
        assert!(route_escape(&mut state, None));
        assert!(!state.query_model.completion.visible);
        assert!(state.scratchpad_open);
        state.query_model.completion.visible = true;
        state.route = Route::Browse;
        assert!(route_escape(&mut state, None));
        assert!(state.query_model.completion.visible);
        assert!(!state.scratchpad_open);
    }

    fn focus_editor(runtime: &mut Runtime<State>) {
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("sql-editor"))
            .expect("mounted SQL editor")
            .rect;
        // Click the editor above the floating suggestions, then place the caret at line end.
        let point = (rect[0] + rect[2] - 8.0, rect[1] + 8.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn a11y_node<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if node.get("key").and_then(|value| value.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(|children| children.as_array())
            .and_then(|children| children.iter().find_map(|child| a11y_node(child, key)))
    }

    #[test]
    fn completion_popup_is_a_listbox_with_the_highlight_as_active_descendant() {
        let mut runtime = Runtime::new(
            completion_scene(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        focus_editor(&mut runtime);
        runtime.key(KeyEvent::from(Key::Down));
        runtime.frame(1.0 / 60.0);

        let tree = runtime.accessibility_json();
        let popup = a11y_node(&tree, query::query_completion::COMPLETION_LIST_KEY)
            .expect("mounted completion popup");
        assert_eq!(popup["role"], "list-box");
        let selected = a11y_node(&tree, &query::query_completion::completion_row_key(1))
            .expect("highlighted suggestion");
        assert_eq!(selected["role"], "list-box-option");
        let editor = a11y_node(&tree, "sql-editor").expect("mounted SQL editor");
        assert_eq!(
            editor["activeDescendant"],
            query::query_completion::completion_row_key(1),
            "the editor names the highlighted suggestion"
        );
    }

    #[test]
    fn mounted_runtime_completion_keys_accept_only_after_navigation() {
        let mut runtime = Runtime::new(
            completion_scene(),
            view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        focus_editor(&mut runtime);
        runtime.key(KeyEvent::from(Key::Down));
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.query_model.completion.explicit_selection);
        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.query_model.editor.text, "SELECT username");
        assert!(!runtime.state.query_model.completion.visible);
    }

    #[test]
    fn mounted_typed_prefix_opens_completion_and_enter_accepts_without_newline() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.query_model.editor = TextEdit::new("SELECT u");
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        focus_editor(&mut runtime);

        let mut tx = Tx::default();
        query::query_completion::poll(&mut runtime.state, 0.0, &mut tx);
        runtime.key(KeyEvent::from(Key::Text("s".into())));
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.query_model.editor.text, "SELECT us");
        assert!(!runtime.state.query_model.completion.visible);
        query::query_completion::poll(
            &mut runtime.state,
            query::query_completion::DEBOUNCE_SECONDS / 2.0,
            &mut tx,
        );
        query::query_completion::poll(
            &mut runtime.state,
            query::query_completion::DEBOUNCE_SECONDS + 0.01,
            &mut tx,
        );

        let snapshot = query::query_completion::CompletionHost::completion_snapshot(&runtime.state)
            .expect("completion snapshot");
        assert_eq!(snapshot.sql.as_ref(), "SELECT us");
        let request = query::QueryCompletionRequest {
            generation: runtime.state.query_model.completion.current_generation(),
            profile_id: snapshot.context.profile_id,
            database: snapshot.context.database,
            tab_id: snapshot.tab_id,
            sql: snapshot.sql.to_string(),
            caret_utf8: snapshot.caret_utf8,
            anchor_utf8: snapshot.anchor_utf8,
            active_table: snapshot.active_table,
            manual: false,
        };
        query::query_completion::completion_completed(
            &mut runtime.state,
            request,
            Ok(vec![my_dbms_ffi::SqlCompletionRecord {
                kind: my_dbms_ffi::SqlCompletionKind::Table,
                label: "users".into(),
                detail: "table".into(),
            }]),
        );
        focus_editor(&mut runtime);
        runtime.frame(1.0 / 60.0);
        runtime.frame(1.0 / 60.0);
        assert!(runtime.state.query_model.completion.visible);
        assert!(runtime
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(query::query_completion::COMPLETION_LIST_KEY)));

        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(1.0 / 60.0);
        assert_eq!(runtime.state.query_model.editor.text, "SELECT users");
        assert!(!runtime.state.query_model.editor.text.contains('\n'));
        assert!(!runtime.state.query_model.completion.visible);
    }

    #[test]
    fn mounted_command_f_opens_results_find_from_the_sql_editor() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (900.0, 620.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        focus_editor(&mut runtime);
        assert!(runtime.state.query_model.editor.focused);

        runtime.key(KeyEvent {
            key: Key::Command('f'),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);

        assert!(runtime.state.query_find_visible);
        assert!(runtime.state.query_find_text.focused);
        assert_eq!(
            runtime.state.query_model.editor.text,
            "SELECT id, email FROM customers WHERE id = 42;"
        );
    }

    #[test]
    fn completion_popup_png_and_accessibility_tree_fit_reference_sizes() {
        use rune::tooling::{headless, Args};
        for (width, height) in [(900u32, 620u32), (1280, 800)] {
            let mut runtime = Runtime::new(
                completion_scene(),
                view,
                (width as f32, height as f32),
                Env::new(false, 1.0),
            );
            runtime.frame(0.0);
            let tree = runtime.accessibility_json();
            assert!(tree.to_string().contains("query-completion-popup"));
            assert!(tree.to_string().contains("username"));
            let prefix = format!("/tmp/mydbms-query-completion-{width}x{height}");
            std::fs::write(
                format!("{prefix}.tree.json"),
                serde_json::to_vec_pretty(&tree).unwrap(),
            )
            .unwrap();
            let png_path = format!("{prefix}.png");
            let spec = AppSpec::new(
                "MyDBMS SQL Completion",
                (width as f32, height as f32),
                completion_scene,
                view,
            );
            let args = Args::parse_from(vec![
                "rune".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                png_path.clone(),
                "--at".into(),
                "0".into(),
            ]);
            headless(App::new(spec).windowless(), args);
            let png = std::fs::read(png_path).expect("rendered SQL completion popup");
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), width);
            assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), height);
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod a11y_roles_and_announcements {
    use super::*;
    use rune::{Env, Runtime};

    fn mounted(state: State) -> Runtime<State> {
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.frame(0.0);
        runtime
    }

    fn a11y_node<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if node.get("key").and_then(|value| value.as_str()) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(|children| children.as_array())
            .and_then(|children| children.iter().find_map(|child| a11y_node(child, key)))
    }

    fn a11y_role(runtime: &Runtime<State>, key: &str) -> Option<String> {
        let tree = runtime.accessibility_json();
        a11y_node(&tree, key)
            .and_then(|node| node.get("role"))
            .and_then(|role| role.as_str())
            .map(str::to_owned)
    }

    /// Every named live region in the tree: (name, politeness).
    fn live_regions(runtime: &Runtime<State>) -> Vec<(String, String)> {
        fn walk(node: &serde_json::Value, out: &mut Vec<(String, String)>) {
            let live = node
                .get("states")
                .and_then(|states| states.as_array())
                .and_then(|states| {
                    states.iter().find_map(|state| {
                        let state = state.as_str()?;
                        state
                            .strip_prefix("live-")
                            .map(|politeness| politeness.to_owned())
                    })
                });
            let name = node.get("name").and_then(|name| name.as_str());
            if let (Some(politeness), Some(name)) = (live, name) {
                if !name.is_empty() {
                    out.push((name.to_owned(), politeness));
                }
            }
            if let Some(children) = node
                .get("children")
                .and_then(|children| children.as_array())
            {
                for child in children {
                    walk(child, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&runtime.accessibility_json(), &mut out);
        out
    }

    #[test]
    fn query_status_exposes_status_and_alert_roles() {
        let mut sql = State::default();
        fixture_sql_scene(&mut sql);
        let runtime = mounted(sql);
        assert_eq!(
            a11y_role(&runtime, "query-status-copy").as_deref(),
            Some("status")
        );

        let mut failed = State::default();
        fixture_sql_scene(&mut failed);
        failed.query_model.error = Some("The query failed.".into());
        let runtime = mounted(failed);
        assert_eq!(
            a11y_role(&runtime, "query-status-copy").as_deref(),
            Some("alert")
        );
    }

    #[test]
    fn browse_error_banner_is_an_alert() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.has_page = false;
        state.error = Some("The page could not be loaded.".into());
        let runtime = mounted(state);

        let tree = runtime.accessibility_json();
        fn has_alert(node: &serde_json::Value) -> bool {
            node.get("role").and_then(|role| role.as_str()) == Some("alert")
                || node
                    .get("children")
                    .and_then(|children| children.as_array())
                    .is_some_and(|children| children.iter().any(has_alert))
        }
        assert!(has_alert(&tree), "{tree}");
    }

    fn prepared_request(state: &mut State, sql: &str) -> query::QueryExecutionRequest {
        let context = query::QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        state
            .query_model
            .controller
            .set_engine(ProfileEngine::MySql);
        match state.query_model.controller.prepare_with_outcome(
            &context,
            sql,
            0,
            query::StatementSelection::Current,
            100,
        ) {
            query::RunOutcome::Dispatched(request) => request,
            other => panic!("expected a dispatched query, got {other:?}"),
        }
    }

    fn empty_result_page() -> TablePageRecord {
        TablePageRecord {
            columns: None,
            column_chunks: Vec::new(),
            offset: 0,
            page_size: 25,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 0,
            column_count: 0,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    fn names_with_role(node: &serde_json::Value, role: &str, out: &mut Vec<String>) {
        if node.get("role").and_then(|value| value.as_str()) == Some(role) {
            if let Some(name) = node.get("name").and_then(|name| name.as_str()) {
                if !name.is_empty() {
                    out.push(name.to_owned());
                }
            }
        }
        if let Some(children) = node
            .get("children")
            .and_then(|children| children.as_array())
        {
            for child in children {
                names_with_role(child, role, out);
            }
        }
    }

    fn dialog_names(runtime: &Runtime<State>) -> Vec<String> {
        let mut out = Vec::new();
        names_with_role(&runtime.accessibility_json(), "dialog", &mut out);
        out
    }

    #[test]
    fn every_modal_root_is_a_named_dialog() {
        let mut cell = State::default();
        fixture_grid_scene(&mut cell);
        cell.cell_editor = Some(cell_editor_view::CellEditorModel::new(
            None,
            cell_editor::CellValue::Text("draft".into()),
            false,
            true,
        ));
        assert!(
            dialog_names(&mounted(cell))
                .iter()
                .any(|name| name == "Cell details"),
            "the cell editor is a named dialog"
        );

        let mut export = State::default();
        fixture_export_scene(&mut export);
        assert!(
            dialog_names(&mounted(export))
                .iter()
                .any(|name| name == "Export rows"),
            "the export chooser is a named dialog"
        );

        let mut profile = State::default();
        fixture_profile_editor_scene(&mut profile);
        assert!(
            dialog_names(&mounted(profile))
                .iter()
                .any(|name| name == "Connection"),
            "the connection form is a named dialog"
        );
    }

    #[test]
    fn row_delete_confirmation_is_a_named_dialog() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.row_delete_confirmation = Some(row_delete_host::Confirmation {
            operation_id: 1,
            sql: vec!["DELETE FROM `t` WHERE `id` = 1001".into()],
            input: my_dbms_ffi::RowDeleteInput { rows: Vec::new() },
            context: row_delete_host::DeleteContext {
                route: Route::Browse,
                tab_id: "tab".into(),
                session_id: "session".into(),
                profile_id: state.profile.clone().unwrap_or_default(),
                database: state.database.clone().unwrap_or_default(),
                table: state.table.clone().unwrap_or_default(),
                table_key: state.grid_key.clone().unwrap_or_default(),
                generation: state.page_generation,
                row_identities: vec!["identity".into()],
            },
            row_count: 1,
        });
        assert!(
            dialog_names(&mounted(state))
                .iter()
                .any(|name| name == "Delete row"),
            "the row delete sheet is a named dialog"
        );
    }

    #[test]
    fn query_completion_announces_finished_and_failure() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let request = prepared_request(&mut state, "SELECT 1");
        state.query_prepared =
            grid::prepare_page("query:announce", &empty_result_page(), None).ok();
        let mut runtime = mounted(state);
        let result = query::QueryRunResult {
            page: empty_result_page(),
            statements_completed: 1,
            continuation_guard: None,
            rerun_notice: None,
        };
        runtime.update(|state, tx| {
            let finished = query_completed_guarded(state, request.generation, Ok(result));
            assert!(finished, "the current generation completes");
            query::query_view::announce_query_outcome(state, tx);
        });
        runtime.frame(1.0 / 60.0);
        let regions = live_regions(&runtime);
        assert!(
            regions
                .iter()
                .any(|(name, politeness)| name.starts_with("Query finished")
                    && politeness == "polite"),
            "{regions:?}"
        );

        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let request = prepared_request(&mut state, "SELECT broken");
        let mut runtime = mounted(state);
        runtime.update(|state, tx| {
            let finished = query_completed_guarded(
                state,
                request.generation,
                Err(my_dbms_ffi::ExplorerError::Connection),
            );
            assert!(finished);
            query::query_view::announce_query_outcome(state, tx);
        });
        runtime.frame(1.0 / 60.0);
        let regions = live_regions(&runtime);
        assert!(
            regions
                .iter()
                .any(|(name, politeness)| name.starts_with("Query failed")
                    && politeness == "assertive"),
            "{regions:?}"
        );
    }
}

#[cfg(all(test, debug_assertions))]
mod unavailable_page_layout_tests {
    use super::*;
    #[test]
    fn selected_table_without_page_shows_status_and_retry_without_losing_context() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_grid_scene(&mut state);
            state.has_page = false;
            state.status = "Not connected · retry to load the selected table".into();
            state.error = Some("Synthetic connection unavailable".into());
            let context = (
                state.profile.clone(),
                state.database.clone(),
                state.table.clone(),
            );
            let mut rt = rune::Runtime::new(state, crate::view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            assert!(elements.iter().any(|e| e
                .text
                .as_deref()
                .is_some_and(|t| t.contains("Not connected"))));
            assert!(!elements
                .iter()
                .any(|e| e.text.as_deref() == Some("No table selected")));
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("browse-page-error")
                    && e.text.as_deref() == Some("Synthetic connection unavailable")));
            let retry = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("browse-page-retry"))
                .unwrap()
                .rect;
            assert!(retry[2] < 250.0, "Retry should remain a compact action");
            assert!(retry[0] >= 0.0 && retry[0] + retry[2] <= size.0);
            assert!(retry[1] >= 0.0 && retry[1] + retry[3] <= size.1);
            rt.pointer_down(retry[0] + retry[2] / 2.0, retry[1] + retry[3] / 2.0);
            rt.pointer_up(retry[0] + retry[2] / 2.0, retry[1] + retry[3] / 2.0);
            rt.frame(0.1);
            assert_eq!(
                (
                    rt.state.profile.clone(),
                    rt.state.database.clone(),
                    rt.state.table.clone()
                ),
                context
            );
            assert_eq!(rt.state.status, "Engine unavailable");
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod query_results_footer_tests {
    use super::*;

    fn four_row_query_scene() -> State {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "email".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![
                    "a@example.test".into(),
                    "b@example.test".into(),
                    "c@example.test".into(),
                    "d@example.test".into(),
                ],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 4,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared =
            grid::prepare_page("query:footer-fixture", &page, None).expect("fixture page");
        state.query_grid.install_page(prepared);
        state
    }

    #[test]
    fn mounted_failed_run_removes_the_previous_rows_and_result_identity() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        assert_eq!(state.query_grid.row_count(), 1);

        let context = query::QueryContext {
            profile_id: "fixture-profile".into(),
            database: "fixture_database".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let generation = match state.query_model.controller.prepare(
            &context,
            "SELECT bad",
            0,
            query::StatementSelection::Current,
            25,
        ) {
            query::PrepareQuery::Dispatch(request) => request.generation,
            other => panic!("expected an armed run: {other:?}"),
        };
        query::query_view::query_completed(
            &mut state,
            generation,
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        );

        assert_eq!(state.query_grid.column_count(), 0);
        assert_eq!(state.query_grid.row_count(), 0);
        assert_eq!(state.query_model.result_rows, 0);
        assert!(!state.query_model.has_more);
        assert!(state.query_model.last_run_sql.is_empty());
        assert!(state.query_model.error.is_some());

        let mut rt = rune::Runtime::new(state, view, (900.0, 620.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(!rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-grid")));
        assert!(rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-status-copy")));
    }

    #[test]
    fn mounted_sql_idle_shows_one_phase_appropriate_empty_state() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            state.route = Route::Sql;
            let mut rt = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            assert_eq!(
                elements
                    .iter()
                    .filter(|element| element.key.as_deref() == Some("query-idle-prompt"))
                    .count(),
                1,
                "exactly one idle empty state at {size:?}"
            );
            assert!(elements.iter().any(|element| {
                element.text.as_deref() == Some("Write a query and press Command-Return")
            }));
            assert!(!elements
                .iter()
                .any(|element| element.text.as_deref() == Some("No result columns")));
            assert!(!elements
                .iter()
                .any(|element| element.key.as_deref() == Some("query-grid")));
            assert!(!elements
                .iter()
                .any(|element| element.key.as_deref() == Some("query-results-footer")));
        }
    }

    #[test]
    fn mounted_sql_running_and_error_use_phase_copy_not_no_columns() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let running_scene = visual_qa_workspace::state_query_running_for_test();
            let mut rt = rune::Runtime::new(running_scene, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let visible = rt
                .elements()
                .iter()
                .filter_map(|element| element.text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                visible.contains("Running query…"),
                "running copy at {size:?}"
            );
            assert!(!visible.contains("No result columns"));

            let error_scene = visual_qa_workspace::state_query_error_for_test();
            let mut rt = rune::Runtime::new(error_scene, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let visible = rt
                .elements()
                .iter()
                .filter_map(|element| element.text.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(
                visible.contains("Query failed: syntax error near SELEC"),
                "error copy at {size:?}"
            );
            assert!(!visible.contains("No result columns"));
        }
    }

    #[test]
    fn mounted_query_results_footer_is_bounded_and_reports_rows_selection_sort_and_read_only() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = four_row_query_scene();
            state.query_local_sort = Some(TableSortInput {
                column: "email".into(),
                direction: TableSortDirection::Ascending,
            });
            state.query_local_sort_generation = state.query_generation;
            let mut rt = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let row_ids = (0..2)
                .map(|index| {
                    rt.state
                        .query_grid
                        .row_identity_at(index)
                        .unwrap()
                        .to_owned()
                })
                .collect::<Vec<_>>();
            let mut rows = rt
                .elements()
                .into_iter()
                .filter(|element| {
                    element.role == "row"
                        && element
                            .key
                            .as_ref()
                            .is_some_and(|key| row_ids.contains(key))
                })
                .collect::<Vec<_>>();
            rows.sort_by(|left, right| left.rect[1].total_cmp(&right.rect[1]));
            assert_eq!(rows.len(), 2, "query grid must expose both fixture rows");
            let x = rows[0].rect[0] + 30.0;
            let y = rows[0].rect[1] + rows[0].rect[3] / 2.0;
            let end = rows[1].rect[1] + rows[1].rect[3] / 2.0;
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods {
                shift: true,
                ..Default::default()
            }));
            rt.pointer_move(x, end);
            rt.pointer_down(x, end);
            rt.pointer_up(x, end);
            rt.frame(1.0 / 60.0);
            rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
            assert_eq!(rt.state.query_grid.selected_row_indices().len(), 2);
            let elements = rt.elements();
            let footer = elements
                .iter()
                .find(|element| element.key.as_deref() == Some("query-results-footer"))
                .expect("mounted query results footer");
            assert!(
                footer.rect[3] <= 36.0,
                "footer must stay one row: {:?}",
                footer.rect
            );
            let texts = elements
                .iter()
                .filter(|element| element.path.contains("query-results-footer"))
                .filter_map(|element| element.text.as_deref())
                .collect::<Vec<_>>();
            assert!(texts.contains(&"Rows 1–4"), "footer texts: {texts:?}");
            assert!(texts.contains(&"2 selected"), "footer texts: {texts:?}");
            assert!(
                texts.contains(&"Sorted by email (ascending)"),
                "footer texts: {texts:?}"
            );
            assert!(texts.contains(&"Query results are read-only"));
        }
    }

    #[test]
    fn mounted_query_results_scratchpad_button_toggles_the_same_panel() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            let mut rt = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let click = |rt: &mut rune::Runtime<State>| {
                let rect = rt
                    .elements()
                    .into_iter()
                    .find(|element| element.key.as_deref() == Some("query-toggle-scratchpad"))
                    .expect("query scratchpad button")
                    .rect;
                rt.pointer_down(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
                rt.pointer_up(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
                rt.frame(0.1);
            };
            click(&mut rt);
            assert!(rt.state.scratchpad_open);
            assert!(rt
                .elements()
                .iter()
                .any(|element| { element.key.as_deref() == Some("scratchpad-panel") }));
            click(&mut rt);
            assert!(!rt.state.scratchpad_open);
        }
    }

    #[test]
    fn query_results_footer_offers_copy_rows_export_and_scratchpad() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            state.query_model.last_run_sql = "SELECT 1".into();
            let mut rt = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            for key in [
                "query-copy-selected",
                "query-export-open",
                "query-export-results-open",
                "query-toggle-scratchpad",
            ] {
                assert!(
                    elements.iter().any(|e| e.key.as_deref() == Some(key)),
                    "missing {key} in the query results action bar"
                );
            }
        }
    }

    #[test]
    fn export_results_button_copies_all_rows_even_with_a_selection() {
        let mut state = four_row_query_scene();
        let selected = state.query_grid.row_identity_at(1).unwrap().to_owned();
        state.query_grid.table_state_mut().select(selected);
        let clipboard = rune::clipboard::memory();
        let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), rune::Env::new(true, 1.0));
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        let click = |rt: &mut rune::Runtime<State>, key: &str, time| {
            let [left, top, width, height] = rt
                .elements()
                .iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key}"))
                .rect;
            let (x, y) = (left + width / 2.0, top + height / 2.0);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(time);
        };

        click(&mut rt, "query-export-results-open", 0.1);
        assert!(rt.state.export_open);
        assert!(rt.state.export_all_rows);
        assert!(rt.elements().iter().any(|e| {
            e.key.as_deref() == Some("export-title")
                && e.text.as_deref() == Some("Export all 4 rows")
        }));

        click(&mut rt, "export-copy-csv", 0.2);
        let csv = clipboard.text().expect("CSV copied");
        assert_eq!(
            csv.lines().collect::<Vec<_>>(),
            [
                "email",
                "a@example.test",
                "b@example.test",
                "c@example.test",
                "d@example.test"
            ]
        );
        assert_eq!(rt.state.status, "All result rows copied");
        assert!(!rt.state.export_open);
    }

    #[test]
    fn singular_count_and_compact_export_preserve_selection_behavior() {
        for size in [(900.0, 620.0), (1280.0, 800.0)] {
            let mut empty = State::default();
            empty.route = Route::Sql;
            let mut empty_rt = rune::Runtime::new(empty, view, size, rune::Env::new(true, 1.0));
            empty_rt.frame(0.0);
            assert!(empty_rt
                .elements()
                .iter()
                .any(|e| { e.key.as_deref() == Some("query-idle-prompt") }));
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            let mut rt = rune::Runtime::new(state, view, size, rune::Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            assert!(elements
                .iter()
                .any(|e| e.key.as_deref() == Some("query-results-count")
                    && e.text.as_deref() == Some("1 row")));
            let pane = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("sql-results"))
                .unwrap()
                .rect;
            let button = elements
                .iter()
                .find(|e| e.key.as_deref() == Some("query-copy-selected"))
                .unwrap()
                .rect;
            assert!(
                (button[0] - pane[0] - 16.0).abs() < 1.0,
                "action bar is inset from the results pane: {button:?} / {pane:?}"
            );
            assert!(
                button[2] < pane[2] / 2.0,
                "button should be compact: {button:?} / {pane:?}"
            );
            let click = |rt: &mut rune::Runtime<State>| {
                let r = rt
                    .elements()
                    .into_iter()
                    .find(|e| e.key.as_deref() == Some("query-export-open"))
                    .unwrap()
                    .rect;
                rt.pointer_down(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
                rt.pointer_up(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
                rt.frame(0.1);
            };
            click(&mut rt);
            assert!(
                !rt.state.export_open,
                "empty selection keeps export disabled"
            );
            let row = rt.state.query_grid.row_identity_at(0).unwrap().to_owned();
            rt.update(|state, _| state.query_grid.table_state_mut().select(row));
            rt.frame(0.2);
            click(&mut rt);
            assert!(rt.state.export_open, "selected row can open export");
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod query_local_sort_tests {
    use super::*;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord};

    const QUERY_SORT_KEY: &str = "query:sort-fixture";

    fn query_sort_scene() -> State {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "email".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![
                    "delta@example.test".into(),
                    "alpha@example.test".into(),
                    "charlie@example.test".into(),
                    "bravo@example.test".into(),
                ],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 4,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared = grid::prepare_page(QUERY_SORT_KEY, &page, None).expect("fixture page");
        state.query_grid.install_page(prepared);
        state
    }

    fn visible_emails(state: &State) -> Vec<String> {
        let source_ids = (0..state.query_grid.row_count())
            .map(|source| state.query_grid.row_identity_at(source).unwrap().to_owned())
            .collect::<Vec<_>>();
        (0..state.query_grid.row_count())
            .map(|visible| {
                let identity = state.query_grid.visible_row_identity_at(visible).unwrap();
                let source = source_ids
                    .iter()
                    .position(|candidate| candidate == identity)
                    .unwrap();
                state
                    .query_grid
                    .raw_cell_value(source, 0)
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }

    fn sorted_emails() -> Vec<String> {
        ["alpha", "bravo", "charlie", "delta"]
            .iter()
            .map(|name| format!("{name}@example.test"))
            .collect()
    }

    fn complete_sort(
        state: &mut State,
        generation: u64,
        sort_generation: u64,
        direction: SortDir,
    ) -> bool {
        let source = state
            .query_grid
            .local_sort_source("email", direction)
            .expect("email column is sortable");
        let prepared = grid::prepare_local_sort(source);
        install_query_local_sort(state, prepared, QUERY_SORT_KEY, generation, sort_generation)
    }

    #[test]
    fn header_menu_current_page_sort_reorders_the_query_grid_without_refetch() {
        let mut state = query_sort_scene();
        let query_generation = state.query_generation;
        let original = visible_emails(&state);
        assert_ne!(original, sorted_emails());

        query_header_menu_sort(
            &mut state,
            "email",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert_eq!(state.query_generation, query_generation);
        assert!(state.query_grid.local_sort_enabled());
        assert_eq!(visible_emails(&state), original, "sort applies on install");

        let sort_generation = state.query_local_sort_generation;
        assert!(complete_sort(
            &mut state,
            query_generation,
            sort_generation,
            SortDir::Ascending
        ));
        assert_eq!(visible_emails(&state), sorted_emails());
        assert_eq!(state.query_generation, query_generation);

        let mut runtime =
            rune::Runtime::new(state, view, (900.0, 620.0), rune::Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime.elements().iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text == "Rows 1–4")));
        assert!(runtime.elements().iter().any(|element| element
            .text
            .as_deref()
            .is_some_and(|text| text == "Sorted by email (ascending)")));
    }

    #[test]
    fn stale_query_generation_rejects_a_page_sort() {
        let mut state = query_sort_scene();
        let query_generation = state.query_generation;
        let original = visible_emails(&state);
        query_header_menu_sort(
            &mut state,
            "email",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        let sort_generation = state.query_local_sort_generation;
        state.query_generation += 1;

        assert!(!complete_sort(
            &mut state,
            query_generation,
            sort_generation,
            SortDir::Ascending
        ));
        assert_eq!(visible_emails(&state), original);
    }

    #[test]
    fn clear_sort_restores_the_original_query_row_order() {
        let mut state = query_sort_scene();
        let query_generation = state.query_generation;
        let original = visible_emails(&state);
        query_header_menu_sort(
            &mut state,
            "email",
            grid::HeaderSortScope::CurrentPage,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        let sort_generation = state.query_local_sort_generation;
        assert!(complete_sort(
            &mut state,
            query_generation,
            sort_generation,
            SortDir::Ascending
        ));
        assert_eq!(visible_emails(&state), sorted_emails());

        query_header_menu_sort(
            &mut state,
            "email",
            grid::HeaderSortScope::Clear,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert!(state.query_local_sort.is_none());
        assert!(!state.query_grid.local_sort_enabled());
        assert_eq!(visible_emails(&state), original);
    }

    #[test]
    fn query_grid_blocks_database_sort_and_header_clicks_stay_page_local() {
        let mut state = query_sort_scene();
        let query_generation = state.query_generation;
        let sort_generation = state.query_local_sort_generation;
        let original = visible_emails(&state);

        query_header_menu_sort(
            &mut state,
            "email",
            grid::HeaderSortScope::Database,
            SortDir::Ascending,
            &mut Tx::default(),
        );
        assert_eq!(state.query_generation, query_generation);
        assert_eq!(state.query_local_sort_generation, sort_generation);
        assert!(state.query_local_sort.is_none());
        assert!(!state.query_grid.local_sort_enabled());
        assert_eq!(visible_emails(&state), original);

        query_grid_sort(&mut state, "email", SortDir::Ascending, &mut Tx::default());
        assert_eq!(state.query_generation, query_generation);
        assert!(state.query_local_sort.is_some());
        assert!(state.query_grid.local_sort_enabled());
    }
}

#[cfg(test)]
mod query_inspector_wiring_tests {
    use super::*;

    fn mounted(state: State) -> rune::Runtime<State> {
        let mut rt = rune::Runtime::new(state, view, (1000.0, 700.0), rune::Env::new(true, 1.0));
        rt.frame(0.0);
        rt
    }

    fn has_key(rt: &rune::Runtime<State>, key: &str) -> bool {
        rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
    }

    /// Drive the exact `on_inspect` hook wired to the query grid. A headless
    /// pointer press hovers a cell and routes `on_open` to the cell editor, so
    /// the hook is invoked directly here just as the grid would on row open.
    fn open_query_inspector(rt: &mut rune::Runtime<State>) {
        rt.update(|state, _| {
            query::query_view::inspect_query_row::<State>(state, 0, &mut Tx::default());
        });
        rt.frame(0.1);
    }

    fn next_query_prepared() -> grid::PreparedGridPage {
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "email".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec!["next@example.test".into()],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 1,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        };
        grid::prepare_page("synthetic-query-next", &page, None).expect("next page is well formed")
    }

    #[test]
    fn wired_row_inspect_hook_opens_the_read_only_inspector() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut rt = mounted(state);

        assert!(!has_key(&rt, "query-inspector"));
        open_query_inspector(&mut rt);

        let model = rt
            .state
            .query_inspector
            .as_ref()
            .expect("the wired inspect hook captures the bounded query row");
        assert_eq!(model.row_index, 0);
        assert_eq!(model.row_number(), 1);
        assert_eq!(model.fields.len(), 1);
        assert_eq!(model.fields[0].column_name, "email");
        assert_eq!(
            model.fields[0].value.as_deref(),
            Some("synthetic@example.test")
        );
        assert!(has_key(&rt, "sql-grid-inspector"));
        assert!(has_key(&rt, "query-inspector"));
    }

    #[test]
    fn stale_query_generation_hides_the_inspector_panel() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut rt = mounted(state);
        open_query_inspector(&mut rt);
        assert!(has_key(&rt, "query-inspector"));

        // A new query generation replaces the grid without going through the
        // host's install path: the captured model is now stale and must hide.
        rt.update(|state, _| state.query_grid.install_page(next_query_prepared()));
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }

        assert!(!has_key(&rt, "query-inspector"));
        assert!(has_key(&rt, "query-inspector-stale"));
    }

    #[test]
    fn the_query_inspector_does_not_appear_in_browse() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut rt = mounted(state);
        open_query_inspector(&mut rt);
        assert!(has_key(&rt, "query-inspector"));

        rt.update(|state, _| state.route = Route::Browse);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }

        assert!(!has_key(&rt, "query-inspector"));
        assert!(!has_key(&rt, "sql-grid-inspector"));
        assert!(has_key(&rt, "browse-grid-inspector"));
    }

    #[test]
    fn closing_and_reopening_query_inspector_clears_the_stale_filter() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut rt = mounted(state);
        open_query_inspector(&mut rt);

        rt.update(|state, _| {
            state
                .query_inspector_filter
                .replace_text("absent_column".to_string());
        });
        assert_eq!(rt.state.query_inspector_filter.text, "absent_column");

        rt.update(|state, _| query::query_view::close_query_inspector::<State>(state));
        assert!(rt.state.query_inspector.is_none());
        assert!(
            rt.state.query_inspector_filter.text.is_empty(),
            "closing the inspector must not leave a stale column filter behind"
        );

        open_query_inspector(&mut rt);
        assert!(rt.state.query_inspector.is_some());
        assert!(
            rt.state.query_inspector_filter.text.is_empty(),
            "a freshly opened inspector must show every column"
        );
    }

    #[test]
    fn installing_a_new_query_page_clears_the_stale_inspector_filter() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        let mut rt = mounted(state);
        open_query_inspector(&mut rt);
        rt.update(|state, _| {
            state
                .query_inspector_filter
                .replace_text("absent_column".to_string());
            state.query_prepared = Some(next_query_prepared());
        });

        let page = TablePageRecord {
            columns: None,
            column_chunks: Vec::new(),
            offset: 0,
            page_size: 0,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 0,
            column_count: 0,
            schema_generation: 0,
            effective_sort: None,
        };
        rt.update(|state, _| {
            query::query_view::QueryConsoleHost::install_query_page(state, page);
        });

        assert!(rt.state.query_inspector.is_none());
        assert!(
            rt.state.query_inspector_filter.text.is_empty(),
            "a new query result must not inherit the previous filter"
        );
    }
}

#[cfg(all(test, debug_assertions))]
mod query_find_tests {
    use super::*;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord};
    use rune::{Env, Key, KeyEvent, Runtime};

    fn query_find_page() -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "email".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![
                    "delta@example.test".into(),
                    "alpha@other.test".into(),
                    "charlie@example.test".into(),
                    "bravo@other.test".into(),
                ],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 4,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    fn install_query_find_page(state: &mut State) {
        let prepared = grid::prepare_page("query:find-fixture", &query_find_page(), None)
            .expect("fixture page");
        state.query_grid.install_page(prepared);
    }

    fn query_find_scene() -> State {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        install_query_find_page(&mut state);
        state
    }

    fn mounted(state: State) -> Runtime<State> {
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(false, 1.0));
        runtime.on_key = Some(copy_shortcut);
        runtime.frame(0.0);
        runtime
    }

    fn press_escape(runtime: &mut Runtime<State>) {
        runtime.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    fn click_element(runtime: &mut Runtime<State>, key: &str) {
        runtime.frame(0.0);
        let rect = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected visible control {key}"))
            .rect;
        let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn command(runtime: &mut Runtime<State>, key: char) {
        runtime.key(KeyEvent {
            key: Key::Command(key),
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
    }

    #[test]
    fn cmd_f_on_sql_route_opens_and_focuses_query_find() {
        let mut runtime = mounted(query_find_scene());
        assert!(!runtime.state.grid_find_visible);

        command(&mut runtime, 'f');
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.route, Route::Sql);
        assert!(runtime.state.query_find_visible);
        assert!(runtime.state.query_find_text.focused);
        assert!(!runtime.state.grid_find_visible);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-grid-find")));
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-find-next")));
    }

    #[test]
    fn cmd_f_opens_results_find_even_from_the_sql_editor() {
        let mut state = query_find_scene();
        state.query_model.editor.focused = true;
        let original_sql = state.query_model.editor.text.clone();
        let mut runtime = mounted(state);

        command(&mut runtime, 'f');

        assert!(runtime.state.query_find_visible);
        assert!(runtime.state.query_find_text.focused);
        assert_eq!(runtime.state.query_model.editor.text, original_sql);
    }

    #[test]
    fn typing_in_query_find_filters_the_query_grid() {
        let mut runtime = mounted(query_find_scene());
        click_element(&mut runtime, "query-find-toggle");
        click_element(&mut runtime, "query-grid-find");

        for ch in "example".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Default::default(),
            });
            runtime.frame(1.0 / 60.0);
        }

        assert_eq!(runtime.state.query_find_text.text, "example");
        assert_eq!(runtime.state.query_grid.find_query(), "example");
        assert_eq!(runtime.state.query_grid.find_count(), 2);
        assert_eq!(runtime.state.query_grid.visible_row_count(), 2);

        click_element(&mut runtime, "query-find-clear");
        assert!(runtime.state.query_grid.find_query().is_empty());
        assert_eq!(runtime.state.query_grid.visible_row_count(), 4);
    }

    #[test]
    fn escape_closes_query_find_before_row_detail() {
        let mut state = State::default();
        fixture_inspector_scene(&mut state);
        state.route = Route::Sql;
        install_query_find_page(&mut state);
        assert!(state.inspector.is_some());
        let mut runtime = mounted(state);
        command(&mut runtime, 'f');
        for ch in "example".chars() {
            runtime.key(KeyEvent {
                key: Key::Text(ch.to_string()),
                mods: Default::default(),
            });
            runtime.frame(1.0 / 60.0);
        }
        assert_eq!(runtime.state.query_grid.find_count(), 2);

        press_escape(&mut runtime);
        runtime.frame(1.0 / 60.0);

        assert!(!runtime.state.query_find_visible);
        assert!(!runtime.state.query_find_text.focused);
        assert!(runtime.state.query_find_text.text.is_empty());
        assert!(runtime.state.query_grid.find_query().is_empty());
        assert!(runtime.state.inspector.is_some());
        assert!(!runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("query-grid-find") && element.focused));
    }

    #[test]
    fn escape_from_the_editor_closes_completion_before_the_find_bar() {
        let mut state = query_find_scene();
        open_query_find(&mut state);
        state.query_model.completion.visible = true;
        state.query_model.completion.items = vec![my_dbms_ffi::SqlCompletionRecord {
            kind: my_dbms_ffi::SqlCompletionKind::Keyword,
            label: "SELECT".into(),
            detail: "keyword".into(),
        }];
        let mut runtime = mounted(state);
        let editor = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some("sql-editor"))
            .expect("SQL editor")
            .rect;
        let point = (editor[0] + editor[2] - 4.0, editor[1] + editor[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);

        press_escape(&mut runtime);
        assert!(
            !runtime.state.query_model.completion.visible,
            "topmost completion layer closes first"
        );
        assert!(runtime.state.query_find_visible, "find stays open");

        press_escape(&mut runtime);
        assert!(!runtime.state.query_find_visible, "next Escape closes find");
    }

    #[test]
    fn stale_query_generation_rejects_a_query_find_edit() {
        let mut state = query_find_scene();
        open_query_find(&mut state);
        apply_query_find(&mut state, "delta".into());
        assert_eq!(state.query_grid.find_query(), "delta");

        let generation = state.query_generation;
        state.query_generation += 1;
        apply_query_find(&mut state, "alpha".into());
        assert_eq!(
            state.query_grid.find_query(),
            "delta",
            "an edit armed for an older result must not filter the new one"
        );
        assert_eq!(state.query_generation, generation + 1);

        open_query_find(&mut state);
        apply_query_find(&mut state, "alpha".into());
        assert_eq!(state.query_grid.find_query(), "alpha");

        let page = TablePageRecord {
            columns: None,
            column_chunks: Vec::new(),
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 0,
            column_count: 0,
            schema_generation: 0,
            effective_sort: None,
        };
        query::query_view::QueryConsoleHost::install_query_page(&mut state, page);
        assert!(!state.query_find_visible);
        assert!(state.query_find_text.text.is_empty());
        assert!(state.query_grid.find_query().is_empty());
    }
}

#[cfg(test)]
mod connection_status_tests {
    use super::*;

    #[test]
    fn connection_status_defaults_to_disconnected_and_records_change_time() {
        let mut state = State::default();
        assert_eq!(state.connection_status, ConnectionStatus::Disconnected);
        assert_eq!(state.connection_status_changed_at, None);

        state.set_connection_status(ConnectionStatus::Connected);
        assert_eq!(state.connection_status, ConnectionStatus::Connected);
        assert!(state.connection_status_changed_at.is_some());
    }

    #[test]
    fn switching_profile_shows_connecting_then_connected_on_catalog_success() {
        let mut state = initial_state();
        begin_profile_connection(&mut state, "profile-1".into());
        assert_eq!(state.connection_status, ConnectionStatus::Connecting);

        let generation = state.database_catalog_generation;
        complete_database_catalog_load(
            &mut state,
            "profile-1",
            generation,
            Ok(vec!["tenant_01".into()]),
            vec![],
        );
        assert_eq!(state.connection_status, ConnectionStatus::Connected);
    }

    #[test]
    fn catalog_failure_marks_connection_failed() {
        let mut state = initial_state();
        begin_profile_connection(&mut state, "profile-1".into());
        let generation = state.database_catalog_generation;

        complete_database_catalog_load(
            &mut state,
            "profile-1",
            generation,
            Err("database connection failed".into()),
            vec![],
        );
        assert_eq!(state.connection_status, ConnectionStatus::Failed);
    }

    #[test]
    fn only_connection_browse_failures_mark_the_connection_down() {
        assert!(is_connection_failure("database connection failed"));
        assert!(!is_connection_failure("query result could not be decoded"));
        assert!(!is_connection_failure(
            "the selected rows could not be copied"
        ));
    }
}

#[cfg(all(test, debug_assertions))]
mod query_tab_isolation_tests {
    use super::*;
    use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord};
    use rune::{Env, Runtime};

    fn two_sql_tabs() -> State {
        let mut state = State::default();
        tabs_host::initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("db_a".into()),
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("db_b".into()),
                        table_name: None,
                    },
                ],
                active_tab_index: 0,
            }),
        );
        let first = state.tabs.as_ref().unwrap().tabs()[0].id.clone();
        let second = state.tabs.as_ref().unwrap().tabs()[1].id.clone();
        for id in [&first, &second] {
            let _ = state.tabs.as_mut().unwrap().select_id(id);
            state.tabs.as_mut().unwrap().active_mut().route = "sql".into();
        }
        let _ = state.tabs.as_mut().unwrap().select_id(&first);
        fixture_sql_scene(&mut state);
        state.route = Route::Sql;
        state
    }

    fn install_find_page(state: &mut State) {
        let page = TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "email".into(),
                data_type: "VARCHAR(64)".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::Text,
                null_bitmap: Vec::new(),
                int64_values: Vec::new(),
                float64_values: Vec::new(),
                string_values: vec![
                    "delta@example.test".into(),
                    "alpha@other.test".into(),
                    "charlie@example.test".into(),
                    "bravo@other.test".into(),
                ],
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 100,
            has_more: false,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: false,
            row_count: 4,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared =
            grid::prepare_page("query:tab-isolation", &page, None).expect("fixture page");
        state.query_grid.install_page(prepared);
    }

    fn second_tab_id(state: &State) -> String {
        state
            .tabs
            .as_ref()
            .expect("workspace")
            .tabs()
            .get(1)
            .expect("second tab")
            .id
            .clone()
    }

    #[test]
    fn switching_sql_tabs_does_not_show_the_previous_tabs_find_or_sort() {
        let mut state = two_sql_tabs();
        install_find_page(&mut state);
        open_query_find(&mut state);
        state.query_find_text.replace_text("example".to_owned());
        apply_query_find(&mut state, "example".into());
        state.query_local_sort = Some(TableSortInput {
            column: "email".into(),
            direction: TableSortDirection::Ascending,
        });
        state.query_local_sort_generation = state.query_generation;
        state.query_grid.set_local_sort_enabled(true);
        assert_eq!(state.query_find_text.text, "example");
        assert!(state.query_find_visible);
        assert!(state.query_local_sort.is_some());

        let target = second_tab_id(&state);
        tabs_host::select(&mut state, &target, &mut Tx::default());

        assert_eq!(state.route, Route::Sql);
        assert!(
            state.query_find_text.text.is_empty(),
            "another SQL tab must not show the previous tab's find text"
        );
        assert!(
            !state.query_find_visible,
            "a find pill open on one tab must not stay open on another"
        );
        assert!(
            state.query_local_sort.is_none(),
            "another SQL tab must not show the previous tab's page sort"
        );
        assert!(!state.query_grid.local_sort_enabled());
    }

    #[test]
    fn find_generation_is_rearmed_so_typing_works_after_a_tab_switch() {
        let mut state = two_sql_tabs();
        install_find_page(&mut state);
        open_query_find(&mut state);
        state.query_find_text.replace_text("example".to_owned());
        apply_query_find(&mut state, "example".into());
        assert_eq!(state.query_grid.find_query(), "example");

        let previous_find_generation = state.query_find_generation;
        let target = second_tab_id(&state);
        tabs_host::select(&mut state, &target, &mut Tx::default());

        assert_ne!(state.query_find_generation, previous_find_generation);
        assert_eq!(state.query_find_generation, state.query_generation);
        assert_eq!(state.query_local_sort_generation, state.query_generation);

        apply_query_find(&mut state, "needle".into());
        assert_eq!(
            state.query_grid.find_query(),
            "needle",
            "a re-armed generation must let typing filter the new tab's results"
        );
    }

    #[test]
    fn query_history_survives_a_sql_tab_switch() {
        use query::query_view::QueryConsoleHost;
        use query_history::{HistoryEntry, HistoryStatus};

        let mut state = two_sql_tabs();
        QueryConsoleHost::record_query_history(
            &mut state,
            HistoryEntry {
                sql: "SELECT 1".into(),
                started_at: std::time::Duration::from_millis(1),
                elapsed_ms: 3,
                row_count: 1,
                status: HistoryStatus::Success,
                profile_id: "p1".into(),
                database: "db_a".into(),
            },
        );

        let target = second_tab_id(&state);
        tabs_host::select(&mut state, &target, &mut Tx::default());

        QueryConsoleHost::record_query_history(
            &mut state,
            HistoryEntry {
                sql: "SELECT 2".into(),
                started_at: std::time::Duration::from_millis(2),
                elapsed_ms: 4,
                row_count: 2,
                status: HistoryStatus::Success,
                profile_id: "p1".into(),
                database: "db_b".into(),
            },
        );

        let history = QueryConsoleHost::query_history(&state).expect("host history");
        assert_eq!(
            history.len_for("p1", "db_a"),
            1,
            "the first tab's run survives the switch in process memory"
        );
        assert_eq!(history.len_for("p1", "db_b"), 1);
    }

    fn click(runtime: &mut Runtime<State>, key: &str) {
        runtime.frame(0.0);
        let point = runtime
            .find(key)
            .unwrap_or_else(|| panic!("expected visible control {key}"));
        runtime.pointer_down(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
    }

    fn two_sql_tabs_with_profiles() -> State {
        let mut state = State::default();
        state.profiles.push(ConnectionProfileRecord {
            id: "p1".into(),
            name: "Synthetic".into(),
            host: "a.invalid".into(),
            port: 3306,
            username: "reader".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: ProfileTlsMode::Required,
            default_database: None,
            folder: None,
            engine: ProfileEngine::MySql,
            d1_account_id: None,
        });
        tabs_host::initialize(
            &mut state,
            Some(startup_session::SavedSession {
                tabs: vec![
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("db_a".into()),
                        table_name: None,
                    },
                    startup_session::SavedSessionTab {
                        profile_id: "p1".into(),
                        database_name: Some("db_b".into()),
                        table_name: None,
                    },
                ],
                active_tab_index: 0,
            }),
        );
        for index in 0..2 {
            let id = state.tabs.as_ref().unwrap().tabs()[index].id.clone();
            let _ = state.tabs.as_mut().unwrap().select_id(&id);
            state.tabs.as_mut().unwrap().active_mut().route = "sql".into();
        }
        let first = state.tabs.as_ref().unwrap().tabs()[0].id.clone();
        let _ = state.tabs.as_mut().unwrap().select_id(&first);
        state.profile = Some("p1".into());
        state.database = Some("db_a".into());
        state.route = Route::Sql;
        state
    }

    fn working_engine(label: &str) -> Arc<ExplorerEngine> {
        let dir =
            std::env::temp_dir().join(format!("mydbms-rune-tab-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("isolated test engine")
    }

    fn worker_sink() -> App<State> {
        let app = App::new(AppSpec::new(
            "query tab worker sink",
            (100.0, 100.0),
            State::default,
            view,
        ));
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(app.handle()));
        app
    }

    fn more_page() -> TablePageRecord {
        TablePageRecord {
            columns: None,
            column_chunks: vec![],
            offset: 0,
            page_size: 25,
            has_more: true,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count: 25,
            column_count: 0,
            schema_generation: 0,
            effective_sort: None,
        }
    }

    fn install_continuation_result(state: &mut State, database: &str, sql: &str, guard_id: u64) {
        let context = query::QueryContext {
            profile_id: "p1".into(),
            database: database.into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request = match state.query_model.controller.prepare(
            &context,
            sql,
            0,
            query::StatementSelection::All,
            25,
        ) {
            query::PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let page = more_page();
        state.query_prepared = grid::prepare_page("query:tab-fixture", &page, None).ok();
        let store = Arc::new(my_dbms_ffi::QueryContinuationStore::new());
        query::query_view::query_completed(
            state,
            request.generation,
            Ok(query::QueryRunResult {
                page,
                statements_completed: 1,
                continuation_guard: Some(store.guard(guard_id)),
                rerun_notice: None,
            }),
        );
    }

    fn install_plan(state: &mut State, database: &str, sql: &str) {
        let context = query::QueryContext {
            profile_id: "p1".into(),
            database: database.into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request =
            match state
                .query_model
                .controller
                .prepare_explain(&context, sql.into(), false)
            {
                query::PrepareExplain::Dispatch(request) => request,
                other => panic!("unexpected: {other:?}"),
            };
        let plan = my_dbms_ffi::ExplainPlan {
            root: Some(my_dbms_ffi::ExplainPlanNode {
                id: 1,
                operation: sql.into(),
                ..Default::default()
            }),
            node_count: 1,
            truncated: false,
            analyze: false,
        };
        query::query_view::explain_completed(state, request.generation, Ok(plan));
    }

    #[test]
    fn query_plan_prompt_uses_explained_statement_and_context() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        state.profile = Some("profile-prompt".into());
        state.database = Some("unrelated_browse_db".into());
        state.table = Some("unrelated_browse_table".into());
        state.query_model.last_run_sql = "SELECT * FROM unrelated_previous_result".into();
        install_plan(&mut state, "db_prompt", "SELECT * FROM bh_candidate");
        let prompt = query_plan_prompt(&state, None);
        assert!(prompt.contains("MySQL query plan review"));
        assert!(prompt.contains("SELECT * FROM bh_candidate"));
        assert!(prompt.contains("bh_candidate"));
        assert!(prompt.contains("db_prompt"));
        assert!(prompt.contains("optimizer estimates"));
        assert!(prompt.contains("projection of parsed plan"));
        for unrelated in [
            "unrelated_browse_db",
            "unrelated_browse_table",
            "unrelated_previous_result",
            "profile-prompt",
        ] {
            assert!(!prompt.contains(unrelated), "{prompt}");
        }
        assert!(prompt.contains("\"root\""));
        assert!(prompt.contains("senior engineer"));
        assert!(prompt.contains("CREATE TABLE and index definitions are unavailable"));
        assert!(!prompt.contains("Prioritized changes"));
        assert!(!prompt.contains("prioritized"));
        assert!(prompt.len() <= ai_context::MAX_PROMPT_BYTES);
        let prompt = query_plan_prompt(
            &state,
            Some((
                "db_prompt".into(),
                "bh_candidate".into(),
                "CREATE TABLE bh_candidate (id INT PRIMARY KEY)".into(),
            )),
        );
        assert!(prompt.contains("schema source: db_prompt.bh_candidate"));
        assert!(prompt.contains("CREATE TABLE bh_candidate (id INT PRIMARY KEY)"));
        assert!(prompt.contains("\"root\""));
    }

    #[test]
    fn query_plan_prompt_survives_a_failed_explain_without_a_plan() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        install_plan(&mut state, "db_prompt", "SELECT * FROM bh_candidate");
        let context = query::QueryContext {
            profile_id: state.profile.clone().unwrap_or_default(),
            database: "db_prompt".into(),
            access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
        };
        let request = match state.query_model.controller.prepare_explain(
            &context,
            "SELECT * FROM bh_candidate".into(),
            false,
        ) {
            query::PrepareExplain::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        query::query_view::explain_completed(
            &mut state,
            request.generation,
            Err(my_dbms_ffi::ExplorerError::OperationTimedOut),
        );
        assert!(state.query_model.controller.explain_error().is_some());
        let prompt = query_plan_prompt(&state, None);
        assert!(prompt.contains("raw plan unavailable"));
        assert!(prompt.contains("plan summary: unavailable"));
    }

    #[test]
    fn query_plan_pane_is_compact_and_offers_a_copy_prompt_button() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        install_plan(&mut state, "db_prompt", "SELECT * FROM bh_candidate");
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let pane = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-plan-pane"))
            .expect("plan pane");
        assert!((pane.rect[3] - 180.0).abs() <= 1.0, "{:?}", pane.rect);
        let button = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-plan-copy-prompt"))
            .expect("copy prompt button");
        assert!(button.rect[3] > 0.0);
        assert!(
            button.rect[1] >= pane.rect[1] && button.rect[1] < pane.rect[1] + 40.0,
            "prompt button must sit inside the plan pane: {:?} vs {:?}",
            button.rect,
            pane.rect
        );
        let tree = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("explain-plan-tree"))
            .expect("plan tree");
        assert!(
            tree.rect[1] + tree.rect[3] <= pane.rect[1] + pane.rect[3] + 1.0,
            "the plan tree must stay inside its bounded pane: {:?} vs {:?}",
            tree.rect,
            pane.rect
        );
    }

    #[test]
    fn empty_query_status_sits_at_the_top_of_the_results_pane() {
        let mut state = State::default();
        state.route = Route::Sql;
        install_plan(&mut state, "db_prompt", "SELECT 1");
        let mut rt = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let elements = rt.elements();
        let pane = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("sql-results"))
            .expect("results pane")
            .rect;
        let status = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("query-status-copy"))
            .expect("status row")
            .rect;
        assert!(
            status[1] <= pane[1] + 64.0,
            "status must not float in the middle of an empty pane: {status:?} vs {pane:?}"
        );
    }

    #[test]
    fn continuation_page_keeps_the_query_find_session_usable() {
        let mut state = State::default();
        fixture_sql_scene(&mut state);
        state.query_find_visible = true;
        state.query_find_generation = 0;
        state.query_model.installing_continuation_page = true;
        install_continuation_result(&mut state, "db_a", "SELECT 1", 42);
        assert_eq!(
            state.query_find_generation, state.query_generation,
            "a continuation must re-arm the find fence for the new generation"
        );
        apply_query_find(&mut state, "needle".into());
        assert_eq!(state.query_grid.find_query(), "needle");
    }

    #[test]
    fn mounted_load_more_recovers_after_a_tab_switch_drops_its_worker() {
        let mut state = two_sql_tabs_with_profiles();
        state.engine = Some(working_engine("load-more-switch"));
        install_continuation_result(&mut state, "db_a", "SELECT first_tab", 11);
        let first_tab = state.tabs.as_ref().unwrap().active().id.clone();
        let sink = worker_sink();

        let mut runtime = Runtime::new(state, view, (2200.0, 1000.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime.state.query_model.has_more);
        // In the tab-initialised mounted shell the results pane is laid out off
        // the right edge, so a pointer press cannot reach the button. Invoke
        // the exact mounted host action the button calls instead.
        query::query_view::load_more(&mut runtime.state);
        assert!(runtime.state.query_model.load_more_in_flight);
        let dispatched_host_generation = runtime.state.query_generation;
        let dispatched_controller_generation = runtime.state.query_model.controller.generation();
        let dispatched_context = runtime.state.query_context_key.clone().unwrap();

        click(&mut runtime, "context-tab-rune-tab-2");
        // The worker's completion is fenced by tab and host generation exactly
        // as the real trampoline fences it; it cannot settle the hidden tab.
        assert!(!query_completion_is_current(
            &runtime.state,
            &dispatched_context,
            &first_tab,
            dispatched_host_generation,
            dispatched_controller_generation,
        ));

        click(&mut runtime, "context-tab-rune-tab-1");
        let model = &runtime.state.query_model;
        assert!(!model.load_more_in_flight, "the stranded flag was reset");
        assert!(model.has_more && model.controller.has_continuation());
        assert!(matches!(
            model.controller.state(),
            query::QueryConsoleState::Succeeded { .. }
        ));
        assert_eq!(
            model.controller.continuation_id(),
            Some(11),
            "the returning tab owns its own continuation"
        );

        let generation_before = runtime.state.query_generation;
        query::query_view::load_more(&mut runtime.state);
        assert!(runtime.state.query_model.load_more_in_flight);
        assert!(runtime.state.query_generation > generation_before);
        assert_eq!(
            runtime.state.query_context_key,
            Some(("p1".into(), "db_a".into()))
        );
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        drop(sink);
    }

    fn partial_result_page(row_count: u32) -> TablePageRecord {
        TablePageRecord {
            columns: Some(vec![TableColumnRecord {
                name: "n".into(),
                data_type: "INT".into(),
                nullable: false,
                column_key: String::new(),
                is_auto_increment: false,
            }]),
            column_chunks: vec![ColumnChunk {
                kind: ColumnKind::SignedInteger,
                null_bitmap: Vec::new(),
                int64_values: (1..=i64::from(row_count)).collect(),
                float64_values: Vec::new(),
                string_values: Vec::new(),
                binary_values: Vec::new(),
                truncated_bitmap: Vec::new(),
            }],
            offset: 0,
            page_size: 25,
            has_more: true,
            connection_acquire_ms: 0,
            metadata_ms: 0,
            query_decode_ms: 0,
            pool_reused: true,
            row_count,
            column_count: 1,
            schema_generation: 1,
            effective_sort: None,
        }
    }

    #[test]
    fn mounted_partial_result_after_cancel_installs_rows_and_keeps_honest_notice() {
        let mut state = two_sql_tabs_with_profiles();
        let sql = "SELECT 1; SELECT 2;";
        let context = query::QueryContext {
            profile_id: "p1".into(),
            database: "db_a".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request = match state.query_model.controller.prepare(
            &context,
            sql,
            0,
            query::StatementSelection::All,
            25,
        ) {
            query::PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        assert_eq!(request.statements.len(), 2);
        state.query_model.active_token = Some(request.token.clone());
        state.query_model.last_run_sql = request.sent_sql();
        state.query_context_key = Some(("p1".into(), "db_a".into()));
        let host_generation = next_generation(&mut state.query_generation);
        let generation = request.generation;
        let tab_id = state.tabs.as_ref().unwrap().active().id.clone();
        let context_key = state.query_context_key.clone().unwrap();
        assert!(query_completion_is_current(
            &state,
            &context_key,
            &tab_id,
            host_generation,
            generation
        ));

        let mut runtime = Runtime::new(state, view, (1400.0, 900.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        // The worker saw the stop after statement 1 had already returned a page.
        runtime.state.query_model.controller.cancel();
        runtime.state.query_model.active_token = None;
        let cancel_notice = query::TAB_SWITCH_CANCELLED_MESSAGE.to_owned();
        runtime.state.query_model.message = cancel_notice.clone();
        let partial = query::QueryRunResult {
            page: partial_result_page(3),
            statements_completed: 1,
            continuation_guard: None,
            rerun_notice: Some(query::PARTIAL_RESULT_NOTICE.to_owned()),
        };

        assert!(!query_completion_is_current(
            &runtime.state,
            &context_key,
            &tab_id,
            host_generation,
            generation
        ));
        assert!(query_completion_is_current_or_partial(
            &runtime.state,
            &context_key,
            &tab_id,
            host_generation,
            generation,
            &Ok(Some(partial.clone())),
        ));
        runtime.state.query_prepared =
            grid::prepare_page("query:partial", &partial.page, None).ok();
        query_completed_guarded(&mut runtime.state, generation, Ok(partial));
        runtime.frame(1.0 / 60.0);

        assert_eq!(runtime.state.query_grid.row_count(), 3);
        assert_eq!(runtime.state.query_model.result_rows, 3);
        assert!(!runtime.state.query_model.has_more);
        assert!(runtime
            .state
            .query_model
            .message
            .starts_with(&cancel_notice));
        assert!(runtime
            .state
            .query_model
            .message
            .contains(query::PARTIAL_RESULT_NOTICE));
        assert!(runtime.state.query_model.error.is_none());

        // A superseded, non-partial completion for the same cancelled run is
        // still fenced and cannot replace the retained rows.
        let stale = query::QueryRunResult {
            page: partial_result_page(9),
            statements_completed: 2,
            continuation_guard: None,
            rerun_notice: None,
        };
        query_completed_guarded(&mut runtime.state, generation, Ok(stale));
        assert_eq!(runtime.state.query_grid.row_count(), 3);
    }

    #[test]
    fn mounted_grid_shape_failure_flags_the_token_before_mapping_to_decode() {
        use settings::TimestampDisplayMode;

        let mut state = two_sql_tabs_with_profiles();
        let context = query::QueryContext {
            profile_id: "p1".into(),
            database: "db_a".into(),
            access_mode: ProfileAccessMode::ReadOnly,
        };
        let request = match state.query_model.controller.prepare(
            &context,
            "SELECT 1",
            0,
            query::StatementSelection::All,
            25,
        ) {
            query::PrepareQuery::Dispatch(request) => request,
            other => panic!("unexpected: {other:?}"),
        };
        let mut malformed = partial_result_page(2);
        malformed.page_size = 1;
        let (result, prepared) = prepare_dispatched_query_result(
            &request,
            query::QueryRunResult {
                page: malformed,
                statements_completed: 1,
                continuation_guard: None,
                rerun_notice: None,
            },
            TimestampDisplayMode::Raw,
            0,
        );
        assert!(matches!(
            result,
            Err(my_dbms_ffi::ExplorerError::QueryDecode)
        ));
        assert!(prepared.is_none());
        assert!(
            request.token.page_shape_failed(),
            "a displayed-page failure must be marked before the FFI mapping"
        );

        state.query_model.active_token = Some(request.token.clone());
        state.query_context_key = Some(("p1".into(), "db_a".into()));
        next_generation(&mut state.query_generation);
        let mut runtime = Runtime::new(state, view, (1400.0, 900.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        query_completed_guarded(&mut runtime.state, request.generation, result);
        assert!(matches!(
            runtime.state.query_model.controller.state(),
            query::QueryConsoleState::Failed { message, .. }
                if message == query::QUERY_PAGE_SHAPE_MESSAGE
        ));
        assert!(!runtime
            .state
            .query_model
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("could not be decoded"));
    }

    #[test]
    fn mounted_two_sql_tabs_keep_plan_visibility_and_continuation_ownership_separate() {
        let mut state = two_sql_tabs_with_profiles();
        state.engine = Some(working_engine("tab-ownership"));
        install_plan(&mut state, "db_a", "SELECT plan_a");
        state.query_model.editor = TextEdit::new("SELECT plan_a");
        state.query_model.last_run_sql = "SELECT plan_a".into();
        let sink = worker_sink();

        let mut runtime = Runtime::new(state, view, (2200.0, 1000.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("explain-plan-tree")));
        assert!(runtime.state.query_model.controller.explain_visible());

        click(&mut runtime, "context-tab-rune-tab-2");
        runtime.frame(0.0);
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("explain-plan-empty")));
        assert!(runtime
            .state
            .query_model
            .controller
            .explain_plan()
            .is_none());

        install_continuation_result(&mut runtime.state, "db_b", "SELECT rows_b", 22);
        runtime.frame(0.0);
        assert_eq!(
            runtime
                .state
                .query_model
                .controller
                .continuation_context()
                .unwrap()
                .database,
            "db_b"
        );
        query::query_view::load_more(&mut runtime.state);
        assert_eq!(
            runtime.state.query_context_key,
            Some(("p1".into(), "db_b".into())),
            "Load more must fetch the active tab's buffer"
        );

        click(&mut runtime, "context-tab-rune-tab-1");
        runtime.frame(0.0);
        let model = &runtime.state.query_model;
        assert!(model.controller.explain_plan().is_some());
        assert!(model.controller.explain_visible());
        assert!(runtime
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some("explain-plan-tree")));
        assert_eq!(model.last_run_sql, "SELECT plan_a");
        assert!(
            model.controller.continuation_context().is_none(),
            "the second tab's continuation must not follow us back"
        );
        assert!(!model.load_more_in_flight);
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        drop(sink);
    }
}

#[cfg(test)]
mod palette_catalog_cache_tests {
    use super::*;

    #[test]
    fn inserting_more_catalogs_than_capacity_keeps_only_the_newest() {
        let mut entries = HashMap::new();
        let mut recency = VecDeque::new();
        for index in 0..PALETTE_CATALOG_CAPACITY + 5 {
            cache_palette_catalog(
                &mut entries,
                &mut recency,
                format!("profile-{index}"),
                vec![format!("db-{index}")],
            );
        }

        assert_eq!(entries.len(), PALETTE_CATALOG_CAPACITY);
        assert_eq!(recency.len(), PALETTE_CATALOG_CAPACITY);
        for index in 0..5 {
            assert!(!entries.contains_key(&format!("profile-{index}")));
        }
        for index in 5..PALETTE_CATALOG_CAPACITY + 5 {
            assert_eq!(
                entries.get(&format!("profile-{index}")),
                Some(&vec![format!("db-{index}")])
            );
        }
    }

    #[test]
    fn refreshing_a_catalog_makes_it_the_most_recent_survivor() {
        let mut cache = PaletteCatalogCache::<String>::default();
        for index in 0..PALETTE_CATALOG_CAPACITY {
            cache.insert(format!("profile-{index}"), vec![format!("db-{index}")]);
        }

        cache.insert("profile-0".into(), vec!["refreshed-db".into()]);
        cache.insert("profile-new".into(), vec!["new-db".into()]);

        assert_eq!(cache.entries.len(), PALETTE_CATALOG_CAPACITY);
        assert!(cache.contains_key("profile-0"));
        assert_eq!(cache.get("profile-0"), Some(&vec!["refreshed-db".into()]));
        assert!(cache.contains_key("profile-new"));
        assert!(!cache.contains_key("profile-1"));
    }

    #[test]
    fn a_catalog_remains_findable_after_unrelated_catalogs_are_evicted() {
        let mut state = State::default();
        for index in 0..PALETTE_CATALOG_CAPACITY + 2 {
            state
                .palette_database_catalogs
                .insert(format!("profile-{index}"), vec![format!("db-{index}")]);
            state.palette_table_catalogs.insert(
                (format!("profile-{index}"), "shared-db".into()),
                vec![format!("table-{index}")],
            );
        }

        assert!(!state.palette_database_catalogs.contains_key("profile-0"));
        assert_eq!(
            state.palette_database_catalogs.get("profile-2"),
            Some(&vec!["db-2".into()])
        );
        assert_eq!(
            state
                .palette_table_catalogs
                .get(&("profile-2".into(), "shared-db".into())),
            Some(&vec!["table-2".into()])
        );

        state
            .palette_table_catalogs
            .retain(|(profile, _), _| profile != "profile-2");
        assert_eq!(
            state.palette_table_catalogs.entries.len(),
            PALETTE_CATALOG_CAPACITY - 1
        );
        assert_eq!(
            state.palette_table_catalogs.recency.len(),
            PALETTE_CATALOG_CAPACITY - 1
        );
    }

    #[test]
    fn entry_or_insert_and_remove_keep_recency_in_sync() {
        let mut cache = PaletteCatalogCache::<String>::default();
        cache
            .entry("profile".into())
            .or_insert_with(|| vec!["db".into()]);
        assert_eq!(cache.get("profile"), Some(&vec!["db".into()]));
        assert_eq!(cache.recency.len(), 1);

        cache
            .entry("profile".into())
            .or_insert_with(|| vec!["ignored".into()]);
        assert_eq!(cache.get("profile"), Some(&vec!["db".into()]));

        assert_eq!(cache.remove("profile"), Some(vec!["db".into()]));
        assert!(cache.recency.is_empty());
        assert!(!cache.contains_key("profile"));
    }

    mod sql_console_hygiene_tests {
        use super::*;
        use rune::Env;

        fn completion_request() -> query::QueryCompletionRequest {
            query::QueryCompletionRequest {
                generation: 1,
                profile_id: "fixture-profile".into(),
                database: "fixture_database".into(),
                tab_id: "tab-1".into(),
                sql: "SELECT".into(),
                caret_utf8: 6,
                anchor_utf8: 6,
                active_table: None,
                manual: true,
            }
        }

        #[test]
        fn dropped_completion_reports_unavailable_on_every_retry() {
            let mut state = State::default();
            state.route = Route::Sql;
            query::query_completion::CompletionHost::dispatch_completion(
                &mut state,
                completion_request(),
            );
            assert_eq!(state.query_model.message, COMPLETION_UNAVAILABLE);
            query::query_completion::CompletionHost::dispatch_completion(
                &mut state,
                completion_request(),
            );
            assert_eq!(
                state.query_model.message, COMPLETION_UNAVAILABLE,
                "retry is not fenced by the previous refusal"
            );
        }

        #[test]
        fn ctrl_space_without_an_engine_reports_unavailable_and_can_be_retried() {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            state.route = Route::Sql;
            state.query_model.editor.focused = true;
            let mut rt = rune::Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
            rt.frame(0.0);
            assert!(
                rt.elements()
                    .into_iter()
                    .find(|element| element.key.as_deref() == Some("sql-editor"))
                    .expect("SQL editor")
                    .focused,
                "editor must own the chord"
            );
            let chord = || rune::KeyEvent {
                key: rune::Key::Text(" ".into()),
                mods: rune::Mods {
                    ctrl: true,
                    ..rune::Mods::default()
                },
            };
            let mut tx = rune::Tx::default();
            for attempt in 0..2 {
                rt.key(chord());
                rt.frame(1.0 / 60.0);
                // Direct Runtime::new has no app poll hook; drive the same
                // shell poll the real app uses. First pass arms the debounce,
                // second delivers the request to the engine-less host.
                shell_poll(&mut rt.state, 0.2 + attempt as f64, &mut tx);
                shell_poll(&mut rt.state, 0.5 + attempt as f64, &mut tx);
                assert_eq!(
                    rt.state.query_model.message, COMPLETION_UNAVAILABLE,
                    "Ctrl+Space attempt {attempt} must surface the honest status"
                );
            }
        }

        #[test]
        fn worker_panic_settles_running_with_the_redacted_message() {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            let context = query::QueryContext {
                profile_id: "fixture-profile".into(),
                database: "fixture_database".into(),
                access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            };
            let generation = match state.query_model.controller.prepare(
                &context,
                "SELECT 1",
                0,
                query::StatementSelection::Current,
                25,
            ) {
                query::PrepareQuery::Dispatch(request) => request.generation,
                other => panic!("expected an armed run: {other:?}"),
            };
            state.query_model.message = "Running query…".into();

            settle_query_worker_panic(&mut state);

            assert_eq!(state.query_model.message, query::worker_panic_message());
            assert!(state.query_model.error.is_some());
            assert!(state.query_model.active_token.is_none());
            assert!(!matches!(
                state.query_model.controller.state(),
                query::QueryConsoleState::Running { .. }
            ));
            let _ = generation;
        }

        #[test]
        fn stale_completion_cannot_clear_a_newer_run_token() {
            let mut state = State::default();
            fixture_sql_scene(&mut state);
            let context = query::QueryContext {
                profile_id: "fixture-profile".into(),
                database: "fixture_database".into(),
                access_mode: my_dbms_ffi::ProfileAccessMode::ReadOnly,
            };
            let request = match state.query_model.controller.prepare(
                &context,
                "SELECT 1",
                0,
                query::StatementSelection::Current,
                25,
            ) {
                query::PrepareQuery::Dispatch(request) => request,
                other => panic!("expected an armed run: {other:?}"),
            };
            state.query_model.message = "Running query…".into();
            let token = request.token.clone();
            state.query_model.active_token = Some(token.clone());

            query_completed_guarded(
                &mut state,
                request.generation + 1,
                Err(my_dbms_ffi::ExplorerError::InvalidQuery),
            );

            assert_eq!(state.query_model.message, "Running query…");
            assert!(state.query_model.active_token.is_some());
            assert!(!token.is_cancelled());
        }

        #[test]
        fn completion_is_dropped_on_focus_loss_and_route_change() {
            let mut state = State::default();
            state.route = Route::Sql;
            state.query_model.completion.visible = true;
            state.sql_completion_editor_focused = true;
            dismiss_completion_on_focus_loss(&mut state, Some("query-grid-find"));
            assert!(!state.query_model.completion.visible);
            assert!(!state.sql_completion_editor_focused);

            state.query_model.completion.visible = true;
            state.sql_completion_editor_focused = true;
            dismiss_completion_on_focus_loss(&mut state, Some("sql-editor"));
            assert!(
                state.query_model.completion.visible,
                "editor keeps its popup"
            );
            change_route(&mut state, Route::Browse, &mut Tx::default());
            assert!(!state.query_model.completion.visible);
        }

        #[test]
        fn sql_preview_and_results_header_are_separate_rows() {
            for size in [(900.0, 620.0), (1280.0, 800.0)] {
                let mut rt = rune::Runtime::new(
                    visual_qa_workspace::state_query_large_find_for_test(),
                    view,
                    size,
                    Env::new(true, 1.0),
                );
                rt.frame(0.0);
                let elements = rt.elements();
                let preview = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("query-result-sql-hidden"))
                    .expect("SQL strip removed")
                    .rect;
                // The old "Results · N rows" header moved into the footer, so
                // the results header is now the grid's own top edge.
                let header = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("query-grid"))
                    .expect("results grid")
                    .rect;
                assert!(
                    preview[1] + preview[3] + 2.0 <= header[1],
                    "preview {preview:?} must not overlap header {header:?} at {size:?}"
                );
            }
        }

        #[test]
        fn idle_prompt_keeps_breathing_room_above_the_splitter() {
            for size in [(900.0, 620.0), (1280.0, 800.0)] {
                let mut rt = rune::Runtime::new(
                    visual_qa_workspace::state_query_idle_for_test(),
                    view,
                    size,
                    Env::new(true, 1.0),
                );
                rt.frame(0.0);
                let elements = rt.elements();
                let prompt = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("query-idle-prompt"))
                    .expect("single idle empty state")
                    .rect;
                let splitter = elements
                    .iter()
                    .find(|element| element.key.as_deref() == Some("sql-results-splitter"))
                    .expect("visible splitter")
                    .rect;
                // The results pane owns the empty state: it sits below the
                // splitter with a visible gap, not against the editor edge.
                assert!(
                    prompt[1] >= splitter[1] + splitter[3] + 8.0,
                    "idle prompt {prompt:?} must sit below splitter {splitter:?} with breathing room at {size:?}"
                );
                assert_eq!(
                    elements
                        .iter()
                        .filter(|element| element.key.as_deref() == Some("query-idle-prompt"))
                        .count(),
                    1
                );
            }
        }

        #[test]
        fn find_bar_labels_and_match_count_are_visible() {
            let mut rt = rune::Runtime::new(
                visual_qa_workspace::state_query_large_find_for_test(),
                view,
                (1280.0, 800.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let texts = rt
                .elements()
                .into_iter()
                .filter_map(|element| element.text)
                .collect::<Vec<_>>();
            for label in ["‹ Prev", "Next ›", "× Clear"] {
                assert!(
                    texts.iter().any(|text| text == label),
                    "find control label {label:?} is missing"
                );
            }
            let status = rt
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("query-find-status"))
                .expect("match position text")
                .text
                .unwrap_or_default();
            assert!(
                status.starts_with("1 / ") && status.ends_with(" matches"),
                "unexpected match position: {status:?}"
            );
        }
    }
}

#[cfg(test)]
mod frontend_coverage_tests {
    use super::*;
    use crate::profile_editor::ProfileEditorHost;
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::cell::Cell;

    fn escape(state: &mut State, focused: Option<&str>) -> bool {
        route_escape(state, focused)
    }

    #[test]
    fn escape_routes_every_app_owned_layer_in_priority_order() {
        let mut state = State::default();
        state.diagnostics.confirmation = Some(diagnostics_host::Confirmation::Clear);
        assert!(!escape(&mut state, None), "a presented alert owns Escape");
        state.diagnostics.confirmation = None;

        state.overview.data_quality.open = true;
        assert!(escape(&mut state, None));
        assert!(!state.overview.data_quality.open);

        state.compare_open = true;
        assert!(escape(&mut state, None));
        assert!(!state.compare_open);

        fixture_profile_editor_scene(&mut state);
        assert!(escape(&mut state, None));
        assert!(state.profile_editor.is_none());

        state.database_select_open = true;
        state.database_chooser_highlight = Some("tenant".into());
        assert!(escape(&mut state, None));
        assert!(!state.database_select_open);
        assert!(state.database_chooser_highlight.is_none());

        state.palette_open = true;
        assert!(escape(&mut state, None));
        assert!(!state.palette_open);

        state.query_inspector = Some(query::query_view::QueryInspectorModel {
            row_index: 0,
            row_identity: "row".into(),
            table_key: "key".into(),
            schema_generation: None,
            fields: Vec::new(),
        });
        assert!(escape(&mut state, None));
        assert!(state.query_inspector.is_none());

        state.route = Route::Sql;
        state.query_model.completion.visible = true;
        assert!(escape(&mut state, None));
        assert!(!state.query_model.completion.visible);

        state.route = Route::Browse;
        state.grid_find_visible = true;
        state.grid_find_text.replace_text("needle".to_owned());
        assert!(escape(&mut state, None));
        assert!(!state.grid_find_visible);
        assert!(state.grid_find_text.text.is_empty());

        state.route = Route::Sql;
        state.query_find_visible = true;
        assert!(escape(&mut state, None));
        assert!(!state.query_find_visible);

        state.scratchpad_ui.clear_confirmation_open = true;
        assert!(escape(&mut state, None));
        assert!(!state.scratchpad_ui.clear_confirmation_open);

        state.scratchpad_open = true;
        assert!(escape(&mut state, None));
        assert!(!state.scratchpad_open);

        state.inspector = Some(crate::grid::inspector::InspectorRow {
            row_index: 0,
            row_identity: "row".into(),
            cells: Vec::new(),
        });
        state.inspector_filter.replace_text("email".to_owned());
        assert!(escape(&mut state, None));
        assert!(state.inspector_filter.text.is_empty());
        assert!(escape(&mut state, None));
        assert!(state.inspector.is_none());

        state.table_search.replace_text("user".to_owned());
        state.table_sidebar_highlight = Some("users".into());
        assert!(escape(&mut state, Some("table-search")));
        assert!(state.table_search.text.is_empty());
        assert!(state.table_sidebar_highlight.is_none());
        state.table_sidebar_highlight = Some("users".into());
        assert!(escape(&mut state, Some("table-sidebar-list")));
        assert!(state.table_sidebar_highlight.is_none());
        assert!(!escape(&mut state, None));
    }

    #[test]
    fn escape_without_a_layer_does_nothing() {
        let mut state = State::default();
        assert!(!route_escape_with_focus(&mut state, &mut Tx::default()));
    }

    #[test]
    fn profile_ids_are_unique_within_one_process() {
        let mut state = State::default();
        let first = state.new_profile_id();
        let second = state.new_profile_id();
        assert!(first.starts_with("rune-profile-"));
        assert_ne!(first, second);
        assert_eq!(state.profile_id_sequence, 2);
    }

    #[test]
    fn profile_editor_cancel_and_missing_input_are_local_no_ops() {
        let mut state = State::default();
        fixture_profile_editor_scene(&mut state);
        let before = state.profile_editor_session_id;
        state.dispatch_profile_editor_action(
            profile_editor::ProfileEditorAction::Cancel,
            None,
            1,
            &mut Tx::default(),
        );
        assert!(state.profile_editor.is_none());
        assert_ne!(state.profile_editor_session_id, before);

        fixture_profile_editor_scene(&mut state);
        let before = state.profile_editor_session_id;
        state.dispatch_profile_editor_action(
            profile_editor::ProfileEditorAction::Save,
            None,
            2,
            &mut Tx::default(),
        );
        assert!(state.profile_editor.is_some());
        assert_eq!(state.profile_editor_session_id, before);

        let generation = state
            .profile_editor
            .as_mut()
            .expect("fixture editor")
            .begin(profile_editor::ProfileEditorAction::Save);
        state.engine = None;
        state.dispatch_profile_editor_action(
            profile_editor::ProfileEditorAction::Save,
            Some(my_dbms_ffi::ConnectionProfileInput {
                id: "p".into(),
                name: "n".into(),
                host: "h".into(),
                port: 3306,
                username: "u".into(),
                password: String::new(),
                replace_saved_password: false,
                access_mode: ProfileAccessMode::ReadOnly,
                tls_mode: my_dbms_ffi::ProfileTlsMode::Disabled,
                default_database: None,
                folder: None,
                engine: my_dbms_ffi::ProfileEngine::MySql,
                d1_account_id: None,
            }),
            generation,
            &mut Tx::default(),
        );
        assert!(state.profile_editor.as_ref().is_some_and(|editor| matches!(
            &editor.status,
            profile_editor::ProfileEditorStatus::Failed(message)
                if message == "Engine unavailable"
        )));
    }

    #[test]
    fn profile_editor_completion_fences_stale_sessions_and_mutations() {
        let saved = my_dbms_ffi::ConnectionProfileRecord {
            id: "p".into(),
            name: "Saved".into(),
            host: "h".into(),
            port: 3306,
            username: "u".into(),
            access_mode: ProfileAccessMode::ReadOnly,
            tls_mode: my_dbms_ffi::ProfileTlsMode::Disabled,
            default_database: None,
            folder: None,
            engine: my_dbms_ffi::ProfileEngine::MySql,
            d1_account_id: None,
        };
        let mut state = State::default();
        fixture_profile_editor_scene(&mut state);
        let session = state.profile_editor_session_id;
        let tested_generation = state
            .profile_editor
            .as_mut()
            .expect("fixture editor")
            .begin(profile_editor::ProfileEditorAction::Test);
        complete_profile_editor_action(
            &mut state,
            session,
            tested_generation,
            profile_editor::ProfileEditorAction::Test,
            None,
            Ok(engine::ProfileEditorResult::Tested),
        );
        assert!(state.profile_editor.as_ref().is_some_and(|editor| matches!(
            &editor.status,
            profile_editor::ProfileEditorStatus::Succeeded(message)
                if message == "Connection succeeded."
        )));

        complete_profile_editor_action(
            &mut state,
            session,
            1,
            profile_editor::ProfileEditorAction::Save,
            Some(("p".into(), 1)),
            Ok(engine::ProfileEditorResult::Saved(saved.clone())),
        );
        assert!(
            !state.profiles.iter().any(|profile| profile.id == "p"),
            "an unrecorded mutation cannot upsert"
        );

        let saved_generation = state
            .profile_editor
            .as_mut()
            .expect("fixture editor")
            .begin(profile_editor::ProfileEditorAction::Save);
        let ticket = state.profile_mutations.enqueue("p");
        let mutation_id = ticket.id();
        ticket.run_result(|| Ok::<_, ()>(())).unwrap();
        state.profile_editor_session_id = session.wrapping_add(1);
        complete_profile_editor_action(
            &mut state,
            session,
            saved_generation,
            profile_editor::ProfileEditorAction::Save,
            Some(("p".into(), mutation_id)),
            Ok(engine::ProfileEditorResult::Saved(saved.clone())),
        );
        assert!(state.profiles.iter().any(|profile| profile.id == "p"));
        assert!(
            state.profile_editor.is_some(),
            "a stale session keeps the editor"
        );

        let current_session = state.profile_editor_session_id;
        let failed_generation = state
            .profile_editor
            .as_mut()
            .expect("fixture editor")
            .begin(profile_editor::ProfileEditorAction::Save);
        complete_profile_editor_action(
            &mut state,
            current_session,
            failed_generation,
            profile_editor::ProfileEditorAction::Save,
            None,
            Err(engine::ProfileActionError {
                kind: engine::ProfileActionErrorKind::ConnectionFailed,
            }),
        );
        assert!(state.profile_editor.as_ref().is_some_and(|editor| matches!(
            editor.status,
            profile_editor::ProfileEditorStatus::Failed(_)
        )));
    }

    #[test]
    fn export_context_identity_detects_every_stale_transition() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.profile = Some("p".into());
        state.database = Some("d".into());
        state.table = Some("t".into());
        let context = SelectedExportContext::capture(&state);
        state.export_generation = 7;
        assert!(export_completion_is_current(
            &state,
            7,
            state.route,
            &context
        ));
        assert!(!export_completion_is_current(
            &state,
            6,
            state.route,
            &context
        ));
        assert!(!export_completion_is_current(
            &state,
            7,
            Route::Sql,
            &context
        ));
        state.table = Some("other".into());
        assert!(!export_completion_is_current(
            &state,
            7,
            Route::Browse,
            &context
        ));
    }

    #[test]
    fn export_and_current_view_sql_error_paths_are_secret_free() {
        let mut state = State::default();
        let mut tx = Tx::default();
        fixture_grid_scene(&mut state);
        state.route = Route::Sql;
        copy_selected_export(
            &mut state,
            &mut tx,
            grid::TypedExportFormat::InsertSql,
            false,
        );
        assert_eq!(
            state.selected_export_error.as_deref(),
            Some("INSERT export is unavailable because query results have no source table")
        );
        save_selected_export(
            &mut state,
            &mut tx,
            grid::TypedExportFormat::InsertSql,
            false,
        );
        assert_eq!(
            state.selected_export_error.as_deref(),
            Some("INSERT export is unavailable because query results have no source table")
        );
        copy_current_view_sql(&mut state, &mut tx);

        state.route = Route::Browse;
        state.has_page = true;
        state.selected_export_error = None;
        copy_current_view_sql(&mut state, &mut tx);
        assert_eq!(
            state.error.as_deref(),
            Some("Current-view SQL is unavailable for this page.")
        );
        let mut other = State::default();
        fixture_grid_scene(&mut other);
        other.error = Some("Unrelated error".into());
        set_selected_export_error(&mut other, "Export failed".into());
        assert_eq!(
            other.error.as_deref(),
            Some("Unrelated error\nExport failed")
        );
    }

    struct JsonHost {
        rendered: Cell<usize>,
    }

    fn json_view(host: &JsonHost, cx: &mut Cx<JsonHost>) -> El {
        let kit = crate::settings_view::appearance::base_kit_for_cx(cx);
        let value = grid::inspector::json::JsonValue::Object(vec![
            grid::inspector::json::JsonObjectMember {
                key: "id".into(),
                value: grid::inspector::json::JsonValue::Number("7".into()),
            },
            grid::inspector::json::JsonObjectMember {
                key: "flags~1".into(),
                value: grid::inspector::json::JsonValue::Array(vec![
                    grid::inspector::json::JsonValue::Boolean(true),
                    grid::inspector::json::JsonValue::Null,
                    grid::inspector::json::JsonValue::String("hello".into()),
                ]),
            },
        ]);
        let mut rendered = host.rendered.get();
        let el = inspector_json_node(&value, "root", "", 0, &mut rendered, &kit);
        host.rendered.set(rendered);
        el
    }

    #[test]
    fn legacy_inspector_json_tree_renders_every_leaf_and_stays_bounded() {
        let mut runtime = Runtime::new(
            JsonHost {
                rendered: Cell::new(0),
            },
            json_view,
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        assert_eq!(runtime.state.rendered.get(), 6);
        let keys: Vec<String> = runtime
            .elements()
            .iter()
            .filter_map(|element| element.key.clone())
            .collect();
        assert!(keys.iter().any(|key| key == "row-inspector-json-node-"));
        assert!(keys
            .iter()
            .any(|key| key == "row-inspector-json-node-/flags~01/0"));

        let mut budget = 0usize;
        let kit = rune_kit::Kit::neutral(true);
        let nested = grid::inspector::json::JsonValue::Array(
            (0..2_000)
                .map(|_| grid::inspector::json::JsonValue::Number("1".into()))
                .collect(),
        );
        let _ = inspector_json_node(&nested, "root", "", 0, &mut budget, &kit);
        assert_eq!(budget, 1_000, "the legacy renderer stops at its node cap");
    }

    #[test]
    fn navigation_helpers_degrade_safely_without_an_engine_or_context() {
        let mut state = State::default();
        choose_profile(&mut state, "p".into());
        assert_eq!(
            state.database_catalog_error.as_deref(),
            Some("Database catalog unavailable: engine is not ready.")
        );
        state.profile = Some("p".into());
        choose_database(&mut state, "d".into());
        assert_eq!(state.status, "Engine unavailable");
        refresh_table_catalog(&mut state);
        reload_database_catalog(&mut state);
        choose_table(&mut state, "events".into(), false);
        assert_eq!(state.table.as_deref(), Some("events"));
        persist_browse_preference(&state);
        schedule_local_sort(&mut state, "email", SortDir::Ascending);
        schedule_query_local_sort(&mut state, "email", SortDir::Descending);
        let load = browse::SortPreferenceLoad {
            profile: "p".into(),
            database: "d".into(),
            table: "events".into(),
            tab_id: "tab".into(),
            generation: 1,
            refresh: false,
        };
        assert!(!sort_preference_load_current(&state, &load));
    }

    #[test]
    fn host_dispatch_paths_without_an_engine_set_redacted_messages() {
        use query::query_completion::CompletionHost;
        use query::query_view::QueryConsoleHost;
        use settings_view::SettingsHost;
        let mut state = State::default();
        state.engine = None;
        state.dispatch_query(query::QueryExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            statements: vec!["SELECT 1".into()],
            row_limit: 25,
            token: query::QueryExecutionToken::new(),
            continuation: None,
        });
        state.dispatch_explain(query::ExplainExecutionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            sql: "SELECT 1".into(),
            analyze: false,
            token: query::QueryExecutionToken::new(),
        });
        state.dispatch_stop_server_query("p".into(), 1);
        state.dispatch_completion(query::QueryCompletionRequest {
            generation: 1,
            profile_id: "p".into(),
            database: "d".into(),
            tab_id: "tab".into(),
            sql: "SELECT".into(),
            caret_utf8: 6,
            anchor_utf8: 6,
            active_table: None,
            manual: true,
        });
        assert_eq!(state.query_model.message, COMPLETION_UNAVAILABLE);
        state.dispatch_settings(settings_view::SettingsAction::Load { generation: 1 });
        assert!(state.settings.load_failed);
    }

    fn selected_export_state() -> State {
        ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = None);
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let id = state
            .grid
            .row_identity_at(0)
            .expect("fixture row")
            .to_owned();
        state.grid.table_state_mut().select(id);
        state
    }

    #[test]
    fn selected_copy_uses_the_synchronous_fallback_and_exact_utf8_bytes() {
        let mut runtime = Runtime::new(
            selected_export_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.update(|state, tx| {
            copy_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
        });
        runtime.frame(0.0);
        let copied = clipboard.text().unwrap_or_default();
        assert!(
            copied.starts_with("1001,"),
            "unexpected CSV: {:?}",
            &*copied
        );
        assert_eq!(runtime.state.status, "Selected rows copied");
        assert!(!runtime.state.export_open);
        assert!(runtime.state.selected_export_error.is_none());
    }

    #[test]
    fn selected_save_dialog_covers_success_cancel_and_write_failure() {
        let dir =
            std::env::temp_dir().join(format!("mydbms-selected-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut runtime = Runtime::new(
            selected_export_state(),
            view,
            (1280.0, 800.0),
            Env::new(true, 1.0),
        );
        runtime.update(|state, tx| {
            save_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
        });
        runtime.frame(0.0);
        let (kind, options) = runtime
            .file_dialog()
            .expect("the synchronous fallback opens a Save dialog");
        assert_eq!(kind, rune::FileDialogKind::Save);
        assert_eq!(options.file_name.as_deref(), Some("fixture_events.csv"));

        runtime.resolve_file_dialog(None).unwrap();
        runtime.frame(0.0);
        assert!(runtime.state.selected_export_error.is_none());

        let destination = dir.join("rows.csv");
        runtime.update(|state, tx| {
            save_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
        });
        runtime.frame(0.0);
        runtime
            .resolve_file_dialog(Some(destination.clone()))
            .unwrap();
        runtime.frame(0.0);
        assert_eq!(runtime.state.status, "Selected rows exported");
        let written = std::fs::read_to_string(&destination).unwrap();
        assert!(written.starts_with("1001,"), "unexpected file: {written:?}");

        runtime.update(|state, tx| {
            save_selected_export(state, tx, grid::TypedExportFormat::Csv, true)
        });
        runtime.frame(0.0);
        runtime.resolve_file_dialog(Some(dir.clone())).unwrap();
        runtime.frame(0.0);
        assert_eq!(
            runtime.state.selected_export_error.as_deref(),
            Some(EXPORT_WRITE_FAILURE_MESSAGE)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_built_in_debug_scene_builds_without_a_live_connection() {
        for (name, apply) in APP_SCENES {
            let mut state = State::default();
            apply(&mut state);
            assert!(
                !state.profiles.is_empty()
                    || !state.tables.is_empty()
                    || state.route != Route::Browse,
                "scene {name} did not install any fixture state"
            );
        }
    }

    #[test]
    fn global_shortcuts_route_tabs_layers_and_find_without_a_runtime() {
        use rune::{Key, KeyEvent, Mods};
        fn key(key: Key, mods: Mods) -> KeyEvent {
            KeyEvent { key, mods }
        }
        fn cmd(ch: char) -> KeyEvent {
            key(
                Key::Command(ch),
                Mods {
                    cmd: true,
                    ..Mods::default()
                },
            )
        }

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let mut tx = Tx::default();

        assert!(copy_shortcut(&mut state, &cmd('k'), &mut tx));
        assert!(state.palette_open);
        state.palette_open = false;

        assert!(copy_shortcut(
            &mut state,
            &key(
                Key::Command('d'),
                Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                }
            ),
            &mut tx
        ));
        assert_eq!(state.route, Route::Diagnostics);
        state.route = Route::Browse;

        assert!(copy_shortcut(&mut state, &cmd('t'), &mut tx));
        assert!(copy_shortcut(&mut state, &cmd('d'), &mut tx));
        assert!(copy_shortcut(&mut state, &cmd('w'), &mut tx));

        assert!(copy_shortcut(&mut state, &cmd('f'), &mut tx));
        assert!(state.grid_find_visible);
        state.grid_find_visible = false;
        state.grid_find_text.focused = false;

        assert!(copy_shortcut(
            &mut state,
            &key(
                Key::Tab,
                Mods {
                    ctrl: true,
                    ..Mods::default()
                }
            ),
            &mut tx
        ));
        assert!(copy_shortcut(
            &mut state,
            &key(
                Key::Command('y'),
                Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                }
            ),
            &mut tx
        ));
        assert!(state.scratchpad_open);
        state.scratchpad_open = false;

        assert!(copy_shortcut(&mut state, &cmd('1'), &mut tx));
        assert!(!copy_shortcut(
            &mut state,
            &key(Key::Escape, Mods::default()),
            &mut tx
        ));
    }

    #[test]
    fn shell_poll_rebuilds_caches_and_arms_timing_without_external_services() {
        let mut state = connections::fixture_state();
        fixture_grid_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.loading = true;
        state.table_load_started_at = Some(std::time::Duration::from_secs(10));
        state.has_page = true;
        state.page_loaded_at = Some(std::time::Duration::from_secs(10));
        let mut tx = Tx::default();
        let _ = shell_poll(&mut state, 1_000.0, &mut tx);
        assert_eq!(state.recent_table_profile_ids.len(), state.profiles.len());
        state.profiles.clear();
        let _ = shell_poll(&mut state, 2_000.0, &mut tx);
        assert!(state.recent_table_profile_ids.is_empty());
    }

    #[test]
    fn ui_labels_are_sentence_case() {
        const ALLOWED: &[&str] = &[
            "SQL", "MySQL", "JSON", "CSV", "ID", "UTC", "D1", "INSERT", "NULL", "PK", "Sequel",
            "Ace", "Markdown", "Rune", "DBMX",
        ];
        const LABELED_ROLES: &[&str] = &[
            "button",
            "menu-item",
            "tab",
            "radio",
            "checkbox",
            "switch",
            "link",
        ];
        fn fields(line: &str) -> Vec<String> {
            let mut parts = Vec::new();
            let mut current = String::new();
            let mut chars = line.chars();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        current.push(ch);
                        if let Some(next) = chars.next() {
                            current.push(next);
                        }
                    }
                    '|' => parts.push(std::mem::take(&mut current)),
                    _ => current.push(ch),
                }
            }
            parts.push(current);
            parts
        }
        fn is_title_word(word: &str) -> bool {
            let mut chars = word.chars();
            matches!(chars.next(), Some(first) if first.is_ascii_uppercase())
                && matches!(chars.next(), Some(second) if second.is_ascii_lowercase())
        }
        fn words(clause: &str) -> Vec<(usize, &str)> {
            let mut found = Vec::new();
            let mut start = None;
            for (index, ch) in clause.char_indices() {
                let word_char = ch.is_ascii_alphanumeric() || matches!(ch, '\'' | '’' | '-');
                match (word_char, start) {
                    (true, None) => start = Some(index),
                    (false, Some(begin)) => {
                        found.push((begin, &clause[begin..index]));
                        start = None;
                    }
                    _ => {}
                }
            }
            if let Some(begin) = start {
                found.push((begin, &clause[begin..]));
            }
            found
        }
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test-fixtures/ui-snapshots");
        let mut violations = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("ui snapshot directory") {
            let path = entry.expect("snapshot entry").path();
            if !path.to_string_lossy().ends_with(".tree.snapshot.txt") {
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let contents = std::fs::read_to_string(&path).expect("read snapshot");
            for line in contents.lines() {
                let fields = fields(line);
                let (Some(role), Some(label)) = (fields.get(1), fields.get(2)) else {
                    continue;
                };
                if !LABELED_ROLES.contains(&role.as_str()) || label.is_empty() {
                    continue;
                }
                for clause in label.split(", ") {
                    for (index, (offset, word)) in words(clause).into_iter().enumerate() {
                        if index == 0 || !is_title_word(word) || ALLOWED.contains(&word) {
                            continue;
                        }
                        let previous = clause[..offset].trim_end().chars().last();
                        if matches!(previous, None | Some('.' | ':' | '·' | '?' | '!')) {
                            continue;
                        }
                        violations.push(format!("{name}: {role} {label:?}: {word}"));
                    }
                }
            }
        }
        violations.sort_unstable();
        violations.dedup();
        assert!(
            violations.is_empty(),
            "Title Case in user-visible labels:\n{}",
            violations.join("\n")
        );
    }

    fn landmark_path(runtime: &Runtime<State>, key: &str) -> String {
        runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{key} is mounted"))
            .path
    }

    #[test]
    fn f6_cycles_focus_through_the_landmark_regions_in_order() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 2);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let landmarks = [
            "context-tab-strip-frame",
            "start-sidebar",
            "start-main-pane",
            "browse-filter-editor",
            "row-inspector",
        ];
        let paths = landmarks.map(|key| (key, landmark_path(&runtime, key)));
        let current_landmark = |runtime: &Runtime<State>| {
            let focused = runtime
                .elements()
                .into_iter()
                .find(|element| element.focused)
                .expect("F6 leaves focus somewhere");
            paths
                .iter()
                .rev()
                .find(|(_, path)| focused.path.starts_with(path.as_str()))
                .map(|(key, _)| *key)
                .unwrap_or_else(|| panic!("{} is inside no landmark", focused.path))
        };
        let mut forward = Vec::new();
        for _ in 0..landmarks.len() * 2 {
            runtime.key(KeyEvent {
                key: Key::Function(6),
                mods: Default::default(),
            });
            runtime.frame(1.0 / 60.0);
            forward.push(current_landmark(&runtime));
        }
        let expected = landmarks.repeat(2);
        assert_eq!(
            forward, expected,
            "F6 rings the landmarks in document order"
        );
        let mut backward = Vec::new();
        for _ in 0..landmarks.len() {
            runtime.key(KeyEvent {
                key: Key::Function(6),
                mods: rune::Mods {
                    shift: true,
                    ..Default::default()
                },
            });
            runtime.frame(1.0 / 60.0);
            backward.push(current_landmark(&runtime));
        }
        assert_eq!(
            backward,
            [
                "browse-filter-editor",
                "start-main-pane",
                "start-sidebar",
                "context-tab-strip-frame",
                "row-inspector",
            ],
            "Shift+F6 walks the ring backwards"
        );
    }

    fn a11y_roles(value: &serde_json::Value, out: &mut Vec<String>) {
        if let Some(role) = value.get("role").and_then(|role| role.as_str()) {
            out.push(role.to_owned());
        }
        if let Some(children) = value
            .get("children")
            .and_then(|children| children.as_array())
        {
            for child in children {
                a11y_roles(child, out);
            }
        }
    }

    #[test]
    fn landmark_regions_expose_navigation_main_complementary_and_search_roles() {
        let mut state = State::default();
        fixture_grid_scene(&mut state);
        state.inspector = grid::inspector::inspect_row(&state.grid, 2);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let mut roles = Vec::new();
        a11y_roles(&runtime.accessibility_json(), &mut roles);
        for role in ["navigation", "main", "complementary", "search"] {
            assert!(
                roles.iter().any(|found| found == role),
                "missing {role} in {roles:?}"
            );
        }
        assert_eq!(
            roles.iter().filter(|role| *role == "navigation").count(),
            2,
            "sidebar and tab strip are both navigation landmarks"
        );
    }

    #[test]
    fn mounted_column_cursor_moves_highlights_opens_and_copies() {
        fn press(runtime: &mut Runtime<State>, key: Key) {
            runtime.key(KeyEvent {
                key,
                mods: Default::default(),
            });
            for _ in 0..30 {
                runtime.frame(1.0 / 60.0);
            }
        }
        fn cursor_rect(runtime: &Runtime<State>) -> Option<[f32; 4]> {
            runtime
                .elements()
                .into_iter()
                .find(|element| element.key.as_deref() == Some("grid-column-cursor"))
                .map(|element| element.rect)
                .filter(|rect| rect[2] > 0.0)
        }

        let mut state = State::default();
        fixture_grid_scene(&mut state);
        let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
        runtime.on_key = Some(copy_shortcut);
        let clipboard = rune::clipboard::memory();
        runtime.use_clipboard(&clipboard);
        runtime.frame(0.0);
        let cell = runtime
            .elements()
            .into_iter()
            .filter(|element| element.role == "gridcell")
            .min_by(|left, right| {
                (left.rect[1], left.rect[0])
                    .partial_cmp(&(right.rect[1], right.rect[0]))
                    .unwrap()
            })
            .expect("mounted grid cell")
            .rect;
        let point = (cell[0] + 8.0, cell[1] + cell[3] / 2.0);
        runtime.pointer_down(point.0, point.1);
        runtime.pointer_up(point.0, point.1);
        runtime.frame(1.0 / 60.0);
        assert!(
            cursor_rect(&runtime).is_none(),
            "the column cursor appears only after an arrow"
        );

        press(&mut runtime, Key::Right);
        let first = cursor_rect(&runtime).expect("the first Right engages the cursor");
        let header_x = runtime
            .elements()
            .into_iter()
            .find(|element| element.role == "columnheader")
            .expect("first column header")
            .rect[0];
        assert!(
            (first[0] - header_x).abs() < 0.5,
            "the mark sits on the first column: {first:?} vs {header_x}"
        );
        press(&mut runtime, Key::Right);
        let second = cursor_rect(&runtime).expect("the second Right moves it");
        assert!(
            (second[0] - (first[0] + first[2])).abs() < 0.5,
            "the header mark follows the column: {second:?} after {first:?}"
        );
        press(&mut runtime, Key::Left);
        let back = cursor_rect(&runtime).expect("Left moves back");
        assert!((back[0] - first[0]).abs() < 0.5, "Left returns: {back:?}");

        press(&mut runtime, Key::Right);
        runtime.key(KeyEvent {
            key: Key::Command('c'),
            mods: rune::Mods {
                cmd: true,
                alt: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        assert_eq!(
            clipboard.text().as_deref().map(String::as_str),
            Some("invoice.created"),
            "Opt-Cmd-C copies the cursor cell"
        );

        runtime.key(KeyEvent {
            key: Key::Command('c'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        runtime.frame(1.0 / 60.0);
        let rows = clipboard.text().expect("Cmd-C copies the selected rows");
        assert_ne!(rows.as_str(), "invoice.created");
        assert!(
            rows.contains("invoice.created"),
            "Cmd-C keeps copying the selected row: {rows:?}"
        );

        runtime.key(KeyEvent::from(Key::Enter));
        runtime.frame(1.0 / 60.0);
        let editor = runtime
            .state
            .cell_editor
            .as_ref()
            .expect("Enter opens the cursor cell");
        assert_eq!(
            editor
                .target
                .as_ref()
                .map(|target| target.target_column.as_str()),
            Some("event")
        );
    }
}
