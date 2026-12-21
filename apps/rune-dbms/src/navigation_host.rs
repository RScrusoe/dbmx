//! Rune application adapters for the existing navigation palette and evidence pad.
use super::*;
use crate::overview::schema_diagnostics;
use command_palette::{
    Action, Database, Destination, Item, Layer, Model, ObjectTarget, Profile, Query, Table,
};
use command_palette_view::{CommandPaletteHost, CommandPaletteViewState};
use scratchpad::{
    InvestigationScratchpad, ScratchpadEntry, ScratchpadEntryId, ScratchpadRowLocation,
};
use scratchpad_view::{ScratchpadHost, ScratchpadPanelState};
use std::rc::Rc;

#[derive(Clone)]
pub(super) struct PendingHistoryNavigation {
    previous: tabs::TabWorkspace,
    target: (String, String, String, String),
}

/// The Swift commands are Control-minus and Control-plus; ⌘[ and ⌘] are the
/// Mac-style equivalents. Keep them out of text inputs and modal editors; the
/// browse grid and table sidebar list remain valid navigation focus targets.
pub(super) fn history_shortcut(event: &rune::KeyEvent, focused: Option<&str>) -> bool {
    if !matches!(
        focused,
        None | Some("browse-grid") | Some("table-sidebar-list")
    ) {
        return false;
    }
    if event.mods.ctrl && !event.mods.cmd {
        return matches!(&event.key, rune::Key::Text(key) if key == "-" || key == "+");
    }
    if event.mods.cmd && !event.mods.shift && !event.mods.alt {
        return matches!(&event.key, rune::Key::Text(key) if key == "[" || key == "]");
    }
    false
}

pub(super) fn step_table_history(state: &mut State, forward: bool) {
    begin_table_history_step(state, forward, |state| {
        super::tabs_host::restore_active(state, true);
    });
}

/// Cancels an unfinished jump when another navigation action takes ownership.
/// A normal table choice keeps the tab that received the jump; tab operations
/// restore the exact prior workspace before continuing.
pub(super) fn cancel_pending_history(state: &mut State, keep_active_tab: bool) -> bool {
    let Some(pending) = state.pending_history_navigation.take() else {
        return false;
    };
    // The history step moved the destination tab's runtime into the live query
    // model. Save it back to that tab (still active at this point) before
    // restoring the prior workspace, or the cancelling tab operation discards it.
    if !keep_active_tab {
        super::tabs_host::snapshot_active(state);
    }
    let active_id = keep_active_tab
        .then(|| {
            state
                .tabs
                .as_ref()
                .map(|workspace| workspace.active().id.clone())
        })
        .flatten();
    state.tabs = Some(pending.previous);
    if let Some(id) = active_id {
        let _ = state
            .tabs
            .as_mut()
            .and_then(|workspace| workspace.select_id(&id).ok().flatten());
    }
    true
}

fn begin_table_history_step(state: &mut State, forward: bool, activate: impl FnOnce(&mut State)) {
    let Some(previous) = state.tabs.clone() else {
        return;
    };
    // Resolve the destination on a throwaway copy first. `snapshot_active` moves
    // the SQL console out of the active shell with no restore, so at a history
    // boundary (no reachable entry) we must bail out before snapshotting anything.
    let destination = {
        let mut probe = previous.clone();
        match probe.step_history(forward) {
            Some(tabs::Effect::Activate {
                tab_id, identity, ..
            }) => match (identity.profile_id, identity.database, identity.table) {
                (Some(profile), Some(database), Some(table)) => (tab_id, profile, database, table),
                _ => return,
            },
            _ => return,
        }
    };

    super::stash_active_browse_state(state);
    super::tabs_host::snapshot_active(state);
    super::tabs_host::retain_active_browse_grid(state);
    let stepped = state
        .tabs
        .as_mut()
        .and_then(|workspace| workspace.step_history(forward));
    if stepped.is_none() {
        state.tabs = Some(previous);
        return;
    }
    state.pending_history_navigation = Some(PendingHistoryNavigation {
        previous,
        target: destination,
    });
    activate(state);
}

/// Successful page installation is the history commit point. The workspace
/// step already moved the stacks, so a history jump itself must not be recorded
/// as a fresh visit.
pub(super) fn page_installed(
    state: &mut State,
    tab_id: &str,
    profile: &str,
    database: &str,
    table: &str,
) {
    let is_current = state.tabs.as_ref().is_some_and(|workspace| {
        let active = workspace.active();
        active.id == tab_id
            && active.identity.profile_id.as_deref() == Some(profile)
            && active.identity.database.as_deref() == Some(database)
            && active.identity.table.as_deref() == Some(table)
    });
    if !is_current {
        return;
    }
    let matches_pending = state
        .pending_history_navigation
        .as_ref()
        .is_some_and(|pending| {
            pending.target == (tab_id.into(), profile.into(), database.into(), table.into())
        });
    if matches_pending {
        state.pending_history_navigation = None;
        super::tabs_host::persist_navigation(state);
    } else if let Some(workspace) = state.tabs.as_mut() {
        workspace.record_visible_table();
    }
}

/// A scratchpad return waits for one exact page generation. When that page
/// fails, the intent can never be satisfied, so settle it with a terminal
/// status instead of leaving the footer on "Returning to captured row…".
fn settle_failed_scratchpad_return(
    state: &mut State,
    tab_id: &str,
    profile: &str,
    database: &str,
    table: &str,
) {
    let Some(pending) = state.pending_scratchpad_return.as_ref() else {
        return;
    };
    let matches_failed_page = pending.tab == tab_id
        && pending.session == tabs_host::active_session_id(state)
        && pending.generation == state.page_generation
        && pending.entry.provenance.profile_id == profile
        && pending.entry.provenance.database_name == database
        && pending.entry.table_name == table;
    if !matches_failed_page {
        return;
    }
    state.status = if pending.entry.provenance.primary_key_values.is_empty() {
        "This capture has no primary key; row navigation is unavailable.".into()
    } else {
        "Unavailable: the captured table page could not be loaded.".into()
    };
    state.pending_scratchpad_return = None;
}

/// A failed current jump rolls back its stack movement and selected context.
/// The failed page callback is already fenced by tab, session, and generation.
pub(super) fn page_failed(
    state: &mut State,
    tab_id: &str,
    profile: &str,
    database: &str,
    table: &str,
) {
    settle_failed_scratchpad_return(state, tab_id, profile, database, table);
    let matches_pending = state
        .pending_history_navigation
        .as_ref()
        .is_some_and(|pending| {
            pending.target == (tab_id.into(), profile.into(), database.into(), table.into())
        });
    if !matches_pending {
        return;
    }
    let pending = state.pending_history_navigation.take().unwrap();
    state.tabs = Some(pending.previous);
    super::tabs_host::restore_active(state, true);
    super::tabs_host::persist_navigation(state);
}

#[cfg(test)]
mod history_shortcut_tests {
    use super::*;
    use rune::{Key, KeyEvent};

    fn event(key: &str, ctrl: bool, cmd: bool) -> KeyEvent {
        let mut event = KeyEvent {
            key: Key::Text(key.into()),
            mods: Default::default(),
        };
        event.mods.ctrl = ctrl;
        event.mods.cmd = cmd;
        event
    }

    /// Two tabs with a back entry pointing at tab 2, so a backward step lands
    /// there while the prior workspace (tab 1 active) is retained as pending.
    fn jump_scene() -> State {
        let mut state = State::default();
        let mut workspace =
            tabs::TabWorkspace::new(|| ("jump-tab-1".into(), "jump-session-1".into()));
        workspace.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile".into()),
            database: Some("database".into()),
            table: Some("a".into()),
        };
        workspace.record_visible_table();
        let _ = workspace.add_blank(|| ("jump-tab-2".into(), "jump-session-2".into()));
        workspace.active_mut().identity = tabs::TabIdentity {
            profile_id: Some("profile".into()),
            database: Some("database".into()),
            table: Some("b".into()),
        };
        workspace.record_visible_table();
        let _ = workspace.select(0);
        workspace.active_mut().identity.table = Some("c".into());
        workspace.record_visible_table();
        state.tabs = Some(workspace);
        state
    }

    fn arm_jump_to_second_tab(state: &mut State) {
        begin_table_history_step(state, false, |state| {
            tabs_host::restore_active(state, false)
        });
        assert!(state.pending_history_navigation.is_some());
        assert_eq!(tabs_host::active_tab_id(state), "jump-tab-2");
    }

    #[test]
    fn history_shortcuts_match_swift_and_leave_text_editing_alone() {
        assert!(history_shortcut(&event("-", true, false), None));
        assert!(history_shortcut(
            &event("+", true, false),
            Some("browse-grid")
        ));
        assert!(history_shortcut(
            &event("-", true, false),
            Some("table-sidebar-list")
        ));
        assert!(history_shortcut(
            &event("+", true, false),
            Some("table-sidebar-list")
        ));
        assert!(!history_shortcut(
            &event("-", true, false),
            Some("filter-value")
        ));
        assert!(!history_shortcut(&event("-", false, false), None));
        assert!(!history_shortcut(&event("-", true, true), None));
        assert!(!history_shortcut(&event("x", true, false), None));
        // ⌘[ / ⌘] are the Mac-style equivalents and stay off text editing too.
        assert!(history_shortcut(&event("[", false, true), None));
        assert!(history_shortcut(
            &event("]", false, true),
            Some("browse-grid")
        ));
        assert!(!history_shortcut(
            &event("[", false, true),
            Some("filter-value")
        ));
        assert!(!history_shortcut(&event("[", true, false), None));
    }

    #[test]
    fn fake_page_completion_commits_back_and_forward_without_re_recording_jumps() {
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
        state.tabs = Some(workspace);

        let fake_page_completion = |state: &mut State| {
            let (tab_id, profile, database, table) = {
                let tab = state.tabs.as_ref().unwrap().active();
                (
                    tab.id.clone(),
                    tab.identity.profile_id.clone().unwrap(),
                    tab.identity.database.clone().unwrap(),
                    tab.identity.table.clone().unwrap(),
                )
            };
            page_installed(state, &tab_id, &profile, &database, &table);
        };
        begin_table_history_step(&mut state, false, fake_page_completion);
        assert_eq!(
            state
                .tabs
                .as_ref()
                .unwrap()
                .active()
                .identity
                .table
                .as_deref(),
            Some("b")
        );
        assert!(state.pending_history_navigation.is_none());
        assert_eq!(state.tabs.as_ref().unwrap().history().back_stack().len(), 1);

        begin_table_history_step(&mut state, true, fake_page_completion);
        assert_eq!(
            state
                .tabs
                .as_ref()
                .unwrap()
                .active()
                .identity
                .table
                .as_deref(),
            Some("c")
        );
        assert!(state.pending_history_navigation.is_none());
        assert_eq!(state.tabs.as_ref().unwrap().history().back_stack().len(), 2);
    }

    #[test]
    fn stepping_past_a_history_boundary_is_a_noop_and_keeps_the_sql_console() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.query_model.editor.text = "SELECT keep me".into();
        let active_before = tabs_host::active_tab_id(&state);
        let runtime_count_before = state.query_tab_runtime.len();
        let grid_key_before = state.grid_key.clone();

        // No table history has been recorded, so both directions are at a
        // boundary. No activation should run and nothing should be snapshotted.
        begin_table_history_step(&mut state, false, |_| {
            panic!("a boundary step must not activate a tab")
        });
        begin_table_history_step(&mut state, true, |_| {
            panic!("a boundary step must not activate a tab")
        });

        assert_eq!(tabs_host::active_tab_id(&state), active_before);
        assert_eq!(state.query_model.editor.text, "SELECT keep me");
        assert_eq!(state.query_tab_runtime.len(), runtime_count_before);
        assert_eq!(state.grid_key, grid_key_before);
        assert!(state.pending_history_navigation.is_none());
    }

    #[test]
    fn cancelled_stale_jump_cannot_pollute_the_next_successful_visit() {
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
        state.tabs = Some(workspace);

        begin_table_history_step(&mut state, false, |_| {});
        assert_eq!(
            state
                .tabs
                .as_ref()
                .unwrap()
                .active()
                .identity
                .table
                .as_deref(),
            Some("b")
        );
        assert!(cancel_pending_history(&mut state, true));
        state.tabs.as_mut().unwrap().active_mut().identity.table = Some("d".into());
        page_installed(&mut state, "history-tab", "profile", "database", "b");
        assert!(!state.tabs.as_ref().unwrap().history().can_forward());
        page_installed(&mut state, "history-tab", "profile", "database", "d");
        assert_eq!(
            state
                .tabs
                .as_ref()
                .unwrap()
                .history()
                .back_stack()
                .last()
                .unwrap()
                .table,
            "c"
        );
        assert!(state.pending_history_navigation.is_none());
    }

    #[test]
    fn cycling_with_a_pending_jump_clears_the_stale_rollback() {
        let mut state = jump_scene();
        arm_jump_to_second_tab(&mut state);

        tabs_host::switch_by_cycle(&mut state, true, &mut Tx::default());

        assert!(
            state.pending_history_navigation.is_none(),
            "cycling must cancel the armed history jump"
        );
        assert_eq!(tabs_host::active_tab_id(&state), "jump-tab-2");
        // The cancelled jump can no longer roll the workspace back to tab 1.
        page_failed(&mut state, "jump-tab-2", "profile", "database", "b");
        assert_eq!(tabs_host::active_tab_id(&state), "jump-tab-2");
    }

    #[test]
    fn reordering_with_a_pending_jump_clears_the_stale_rollback() {
        let mut state = jump_scene();
        arm_jump_to_second_tab(&mut state);

        tabs_host::reorder(&mut state, "jump-tab-2", 0);

        assert!(
            state.pending_history_navigation.is_none(),
            "reordering must cancel the armed history jump"
        );
        assert_eq!(tabs_host::active_tab_id(&state), "jump-tab-2");
        page_failed(&mut state, "jump-tab-2", "profile", "database", "b");
        assert_eq!(tabs_host::active_tab_id(&state), "jump-tab-2");
    }

    #[test]
    fn cancelling_a_pending_jump_preserves_the_destination_query_draft() {
        let mut state = jump_scene();
        // Tab 2's find/sort lives only in its runtime, not on the tab, so it is
        // a reliable signal that the live query state was saved back correctly.
        let _ = state.tabs.as_mut().unwrap().select_id("jump-tab-2");
        state.query_find_text.replace_text("destination-find");
        state.query_find_visible = true;
        state.query_local_sort = Some(TableSortInput {
            column: "email".into(),
            direction: TableSortDirection::Ascending,
        });
        state.query_grid.set_local_sort_enabled(true);
        // Leaving tab 2 snapshots its find/sort into runtime[tab2].
        tabs_host::select(&mut state, "jump-tab-1", &mut Tx::default());
        assert!(!state.query_find_visible);

        arm_jump_to_second_tab(&mut state);
        assert_eq!(state.query_find_text.text, "destination-find");
        assert!(state.query_find_visible);
        assert!(state.query_grid.local_sort_enabled());

        // A new tab cancels the pending jump. The destination's query context
        // must be snapshotted back, not discarded with the consumed runtime.
        tabs_host::add(&mut state);
        assert!(state.pending_history_navigation.is_none());
        tabs_host::select(&mut state, "jump-tab-1", &mut Tx::default());
        assert!(!state.query_find_visible);
        tabs_host::select(&mut state, "jump-tab-2", &mut Tx::default());
        assert_eq!(state.query_find_text.text, "destination-find");
        assert!(state.query_find_visible);
        assert!(state.query_grid.local_sort_enabled());
    }
}

pub(super) fn show_palette(state: &mut State) {
    show_palette_in(state, Layer::Default);
}

fn show_palette_in(state: &mut State, layer: Layer) {
    cache_active_catalogs(state);
    next_generation(&mut state.palette_generation);
    state.palette_open = true;
    state.palette_error = None;
    state.palette_loading = false;
    state.palette_ui = CommandPaletteViewState::default();
    state.palette_ui.query.focused = true;
    state.palette_layer = layer;
    rerank(state);
}

/// Cmd-P: the palette opens on this database's tables, so quick switching
/// never leaves the table layer. Without a database it is the usual palette.
pub(super) fn show_table_palette(state: &mut State) {
    let layer = match (&state.profile, &state.database) {
        (Some(profile_id), Some(database)) => Layer::Tables {
            database: Database {
                profile_id: profile_id.clone(),
                name: database.clone(),
            },
        },
        _ => Layer::Default,
    };
    show_palette_in(state, layer);
}

fn switch_layer(state: &mut State, layer: Layer) {
    if state.palette_layer != layer {
        next_generation(&mut state.palette_generation);
        state.palette_loading = false;
        state.palette_layer = layer;
    }
}

fn cache_active_catalogs(state: &mut State) {
    if let Some(profile_id) = state.profile.as_ref() {
        state
            .palette_database_catalogs
            .entry(profile_id.clone())
            .or_insert_with(|| state.databases.clone());
        if let Some(database) = state.database.as_ref() {
            state
                .palette_table_catalogs
                .entry((profile_id.clone(), database.clone()))
                .or_insert_with(|| state.tables.clone());
        }
    }
}

fn action_candidates() -> Vec<Item> {
    Action::ALL
        .into_iter()
        .map(|action| {
            let mut item = Item::action(action);
            item.subtitle = Some(match action {
                Action::DuplicateTab => {
                    "Duplicate the current context with its applied request.".into()
                }
                Action::NewTab => "Open a blank context tab.".into(),
                Action::ExportTable => "Save every row from the current table.".into(),
                Action::OpenDiagnostics => "Open the session query and performance trace.".into(),
                Action::BrowseTable => {
                    "Browse a connection and its database using the current workspace.".into()
                }
                _ => item.subtitle.take().unwrap_or_default(),
            });
            item
        })
        .collect()
}

fn pinned_table_ids(state: &State) -> HashSet<String> {
    state
        .pinned_tables
        .iter()
        .map(|pin| {
            format!(
                "table:{}:{}:{}",
                pin.profile_id, pin.database_name, pin.table_name
            )
        })
        .collect()
}

/// Search-ready candidate rows and their pinned-id set, cached for one
/// (layer, catalog revision, pins revision). Typing only re-ranks; it never
/// rebuilds every row or its lowercased graphemes.
#[derive(Default)]
pub(crate) struct PaletteCandidatesCache {
    key: Option<PaletteCandidatesKey>,
    prepared: Rc<[command_palette::PreparedItem]>,
    pinned_ids: Rc<HashSet<String>>,
}

#[derive(Clone, PartialEq, Eq)]
struct PaletteCandidatesKey {
    layer: Layer,
    catalog_revision: u64,
    pins_revision: u64,
}

/// Fingerprint of every input `candidates` reads. Big catalogs contribute their
/// O(1) revision counters; the small per-session lists are hashed exactly.
fn palette_catalog_revision(state: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    state.palette_generation.hash(&mut hasher);
    state.tables_revision.hash(&mut hasher);
    state.recent_table_history_revision.hash(&mut hasher);
    state.profile.hash(&mut hasher);
    state.database.hash(&mut hasher);
    state.table.hash(&mut hasher);
    for profile in &state.profiles {
        profile.id.hash(&mut hasher);
    }
    for snippet in &state.saved_snippets {
        snippet.id.hash(&mut hasher);
    }
    for recent in &state.quick_connects {
        recent.profile_id.hash(&mut hasher);
        recent.database_name.hash(&mut hasher);
        recent.table_name.hash(&mut hasher);
    }
    for tab in &state.tab_items {
        tab.id.hash(&mut hasher);
        tab.title.hash(&mut hasher);
    }
    if let Some(tabs) = &state.tabs {
        tabs.active().id.hash(&mut hasher);
    }
    // Only the active layer's catalog can change its rows, so unrelated
    // catalog revisions never invalidate this cache.
    match &state.palette_layer {
        Layer::BrowseDatabases { .. } | Layer::Databases => {
            state.palette_database_catalogs.revision().hash(&mut hasher)
        }
        Layer::BrowseTables { .. } | Layer::Tables { .. } => {
            state.palette_table_catalogs.revision().hash(&mut hasher)
        }
        Layer::Objects => schema_diagnostics::object_catalog::revision().hash(&mut hasher),
        _ => {}
    }
    hasher.finish()
}

fn palette_pins_revision(state: &State) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for pin in &state.pinned_tables {
        pin.profile_id.hash(&mut hasher);
        pin.database_name.hash(&mut hasher);
        pin.table_name.hash(&mut hasher);
    }
    hasher.finish()
}

fn cached_candidates(
    state: &mut State,
) -> (Rc<[command_palette::PreparedItem]>, Rc<HashSet<String>>) {
    let key = PaletteCandidatesKey {
        layer: state.palette_layer.clone(),
        catalog_revision: palette_catalog_revision(state),
        pins_revision: palette_pins_revision(state),
    };
    if state.palette_candidates.key.as_ref() == Some(&key) {
        return (
            Rc::clone(&state.palette_candidates.prepared),
            Rc::clone(&state.palette_candidates.pinned_ids),
        );
    }
    let prepared: Rc<[command_palette::PreparedItem]> = candidates(state)
        .into_iter()
        .map(command_palette::PreparedItem::new)
        .collect();
    let pinned_ids = Rc::new(pinned_table_ids(state));
    state.palette_candidates = PaletteCandidatesCache {
        key: Some(key),
        prepared: Rc::clone(&prepared),
        pinned_ids: Rc::clone(&pinned_ids),
    };
    (prepared, pinned_ids)
}

fn rerank(state: &mut State) {
    let query = state.palette_ui.query.text.clone();
    let parsed = Query::parse(&query, &state.palette_layer);
    state.palette_layer = parsed.layer;
    if parsed.text != query {
        let focused = state.palette_ui.query.focused;
        state.palette_ui.query.replace_text(parsed.text.clone());
        state.palette_ui.query.focused = focused;
    }
    let (items, pinned_ids) = cached_candidates(state);
    state.palette_results = Model.rank_promoting_pins(&items, &parsed.text, &pinned_ids);
    state.palette_ui.highlight.reset();
}

fn candidates(state: &State) -> Vec<Item> {
    let mut items = Vec::new();
    let profiles = || {
        state
            .profiles
            .iter()
            .map(|profile| Profile {
                id: profile.id.clone(),
                name: profile.name.clone(),
                host: profile.host.clone(),
                port: profile.port,
                access_mode: match profile.access_mode {
                    ProfileAccessMode::ReadOnly => "Read only",
                    ProfileAccessMode::ReadWrite => "Read/write",
                }
                .into(),
            })
            .collect::<Vec<_>>()
    };
    match &state.palette_layer {
        Layer::Default => {
            items.extend(action_candidates());
            for snippet in &state.saved_snippets {
                items.push(Item {
                    id: format!("snippet:{}", snippet.id),
                    title: snippet.name.clone(),
                    subtitle: Some(format!(
                        "Saved snippet · {}",
                        crate::query_history::preview_sql(&snippet.sql, 42)
                    )),
                    destination: Destination::SavedSnippet {
                        id: snippet.id.clone(),
                        name: snippet.name.clone(),
                        sql: snippet.sql.clone(),
                    },
                    recency_rank: None,
                    frequency: None,
                    // Name-only lookup: no keyword/abbreviation binding (F-092).
                    search_text: Some(snippet.name.clone()),
                });
            }
            for profile in profiles() {
                items.push(Item {
                    id: format!("connection:{}", profile.id),
                    title: profile.name.clone(),
                    subtitle: Some(format!(
                        "{}:{} · {}",
                        profile.host, profile.port, profile.access_mode
                    )),
                    destination: Destination::Connection(profile),
                    recency_rank: None,
                    frequency: None,
                    search_text: None,
                });
            }
            if let (Some(profile_id), Some(database)) = (&state.profile, &state.database) {
                for table in &state.tables {
                    let table = Table {
                        database: Database {
                            profile_id: profile_id.clone(),
                            name: database.clone(),
                        },
                        name: table.clone(),
                    };
                    items.push(Item::table(
                        table,
                        "table:",
                        Some("Current database".into()),
                    ));
                }
            }
            for recent in &state.quick_connects {
                let profile = state
                    .profiles
                    .iter()
                    .find(|profile| profile.id == recent.profile_id);
                let Some(profile) = profile else { continue };
                let table = Table {
                    database: Database {
                        profile_id: recent.profile_id.clone(),
                        name: recent.database_name.clone(),
                    },
                    name: recent.table_name.clone(),
                };
                items.push(Item {
                    id: format!(
                        "recent:{}:{}:{}",
                        recent.profile_id, recent.database_name, recent.table_name
                    ),
                    title: format!("{}.{}", recent.database_name, recent.table_name),
                    subtitle: Some(format!("Recent · {}", profile.name)),
                    destination: Destination::RecentDestination {
                        table,
                        context_id: recent.profile_id.clone(),
                    },
                    recency_rank: None,
                    frequency: None,
                    search_text: Some(format!(
                        "{} {} {}",
                        profile.name, recent.database_name, recent.table_name
                    )),
                });
            }
            for tab in &state.tab_items {
                items.push(Item {
                    id: format!("tab:{}", tab.id),
                    title: tab.title.clone(),
                    subtitle: Some("Open tab".into()),
                    destination: Destination::Tab {
                        context_id: tab.id.clone(),
                        title: tab.title.clone(),
                    },
                    recency_rank: (tabs_host::active_tab_id(state) == tab.id).then_some(-1),
                    frequency: None,
                    search_text: None,
                });
            }
        }
        Layer::Connections => {
            for profile in profiles() {
                items.push(Item {
                    id: format!("connection:{}", profile.id),
                    title: profile.name.clone(),
                    subtitle: Some(format!(
                        "{}:{} · {}",
                        profile.host, profile.port, profile.access_mode
                    )),
                    destination: Destination::Connection(profile),
                    recency_rank: None,
                    frequency: None,
                    search_text: None,
                });
            }
        }
        Layer::BrowseDatabases { profile_id } => {
            let databases = state.palette_database_catalogs.get(profile_id).or_else(|| {
                (state.profile.as_deref() == Some(profile_id)).then_some(&state.databases)
            });
            if let Some(databases) = databases {
                items.extend(databases.iter().map(|name| {
                    Item::database(
                        Database {
                            profile_id: profile_id.clone(),
                            name: name.clone(),
                        },
                        "database:",
                    )
                }));
            }
        }
        Layer::BrowseTables { database } | Layer::Tables { database } => {
            let key = (database.profile_id.clone(), database.name.clone());
            let tables = state.palette_table_catalogs.get(&key).or_else(|| {
                (state.profile.as_deref() == Some(database.profile_id.as_str())
                    && state.database.as_deref() == Some(database.name.as_str()))
                .then_some(&state.tables)
            });
            if let Some(tables) = tables {
                items.extend(tables.iter().map(|name| {
                    Item::table(
                        Table {
                            database: database.clone(),
                            name: name.clone(),
                        },
                        "table:",
                        None,
                    )
                }));
            }
        }
        Layer::Databases => {
            if let Some(profile_id) = &state.profile {
                let databases = state
                    .palette_database_catalogs
                    .get(profile_id)
                    .unwrap_or(&state.databases);
                items.extend(databases.iter().map(|name| {
                    Item::database(
                        Database {
                            profile_id: profile_id.clone(),
                            name: name.clone(),
                        },
                        "database:",
                    )
                }));
            }
        }
        Layer::RecentTables => {
            for recent in &state.quick_connects {
                let table = Table {
                    database: Database {
                        profile_id: recent.profile_id.clone(),
                        name: recent.database_name.clone(),
                    },
                    name: recent.table_name.clone(),
                };
                items.push(Item {
                    id: format!(
                        "recent:{}:{}:{}",
                        recent.profile_id, recent.database_name, recent.table_name
                    ),
                    title: format!("{}.{}", recent.database_name, recent.table_name),
                    subtitle: Some("Recent table".into()),
                    destination: Destination::RecentDestination {
                        table,
                        context_id: recent.profile_id.clone(),
                    },
                    recency_rank: None,
                    frequency: None,
                    search_text: None,
                });
            }
        }
        Layer::Actions => items.extend(action_candidates()),
        Layer::Objects => {
            items.push(Item::action(Action::RefreshObjectCatalog));
            if let (Some(profile), Some(database)) = (&state.profile, &state.database) {
                if let Some(catalog) = schema_diagnostics::object_catalog::cached(profile, database)
                {
                    items.extend(
                        command_palette::object_catalog_items(profile, database, &catalog.objects)
                            .into_iter()
                            .map(|row| row.item),
                    );
                }
            }
        }
    }
    items
}

fn load_database_catalog(state: &mut State, profile_id: String, refresh: bool) {
    if state.palette_loading {
        return;
    }
    if !refresh && state.palette_database_catalogs.contains_key(&profile_id) {
        rerank(state);
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.palette_error = Some("Database catalog unavailable: engine is not ready.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.palette_error = Some("Database catalog unavailable: app handle is missing.".into());
        return;
    };
    let generation = next_generation(&mut state.palette_generation);
    state.palette_loading = true;
    state.palette_error = None;
    let profile_check = profile_id.clone();
    std::thread::spawn(move || {
        let result = engine::database_catalog(engine, profile_id);
        handle.update(move |state, _| {
            if state.palette_open && state.palette_generation == generation && matches!(state.palette_layer, Layer::BrowseDatabases { ref profile_id } if profile_id == &profile_check) {
                apply_database_catalog_result(state, &profile_check, result);
            }
        });
    });
}

/// Install a palette catalog result and reconcile the browse chooser's shared
/// navigation state. Kept separate from the generation/layer fence so the
/// reconciliation can be exercised without a worker thread or live engine.
fn apply_database_catalog_result(
    state: &mut State,
    profile_id: &str,
    result: Result<Vec<String>, String>,
) {
    state.palette_loading = false;
    match result {
        Ok(databases) => {
            state
                .palette_database_catalogs
                .insert(profile_id.to_owned(), databases.clone());
            if state.profile.as_deref() == Some(profile_id) {
                state.databases = databases;
                // The chooser error banner and connection health belong to the
                // active profile. A refreshed catalog verifies that connection,
                // so clear a stale failure left by the browse load path.
                state.database_catalog_error = None;
                state.set_connection_status(ConnectionStatus::Connected);
            }
            state.palette_error = None;
        }
        Err(error) => state.palette_error = Some(error),
    }
    rerank(state);
}

fn load_table_catalog(state: &mut State, database: Database, refresh: bool) {
    if state.palette_loading {
        return;
    }
    if !refresh
        && state
            .palette_table_catalogs
            .contains_key(&(database.profile_id.clone(), database.name.clone()))
    {
        rerank(state);
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.palette_error = Some("Table catalog unavailable: engine is not ready.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.palette_error = Some("Table catalog unavailable: app handle is missing.".into());
        return;
    };
    let generation = next_generation(&mut state.palette_generation);
    state.palette_loading = true;
    state.palette_error = None;
    let profile = database.profile_id.clone();
    let name = database.name.clone();
    std::thread::spawn(move || {
        let result = engine::table_catalog(engine, profile.clone(), name.clone(), refresh);
        handle.update(move |state, _| {
            if state.palette_open && state.palette_generation == generation && matches!(&state.palette_layer, Layer::BrowseTables { database: current } | Layer::Tables { database: current } if current == &database) {
                state.palette_loading = false;
                match result {
                    Ok(tables) => {
                        state
                            .palette_table_catalogs
                            .insert((profile.clone(), name.clone()), tables.clone());
                        if state.profile.as_deref() == Some(profile.as_str()) && state.database.as_deref() == Some(name.as_str()) {
                            state.install_tables(tables);
                        }
                        state.palette_error = None;
                    }
                    Err(error) => state.palette_error = Some(error),
                }
                rerank(state);
            }
        });
    });
}

/// Loads the bounded current-database object catalog on first use or explicit
/// refresh. Generation, layer and (profile, database) fence every late result.
fn load_object_catalog(state: &mut State, refresh: bool) {
    let (Some(profile), Some(database)) = (state.profile.clone(), state.database.clone()) else {
        state.palette_error = Some("Object catalog needs a connection and database.".into());
        return;
    };
    // An explicit refresh must drop the process-lifetime snapshot; a first use
    // keeps the cached copy and never rewrites it implicitly.
    if refresh {
        schema_diagnostics::object_catalog::invalidate();
    }
    if !refresh && schema_diagnostics::object_catalog::cached(&profile, &database).is_some() {
        rerank(state);
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.palette_error = Some("Object catalog unavailable: engine is not ready.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.palette_error = Some("Object catalog unavailable: app handle is missing.".into());
        return;
    };
    let generation = next_generation(&mut state.palette_generation);
    state.palette_loading = true;
    state.palette_error = None;
    let identity = (profile.clone(), database.clone());
    std::thread::spawn(move || {
        let result = engine.object_catalog(profile, database);
        handle.update(move |state, _| {
            if !state.palette_open
                || state.palette_generation != generation
                || !matches!(state.palette_layer, Layer::Objects)
            {
                return;
            }
            let current = match (&state.profile, &state.database) {
                (Some(profile), Some(database)) => (profile.clone(), database.clone()),
                _ => return,
            };
            if current != identity {
                return;
            }
            state.palette_loading = false;
            match result {
                Ok(catalog) => {
                    if catalog.unsupported {
                        state.palette_error =
                            Some("Object search is unsupported for this connection.".into());
                    } else {
                        schema_diagnostics::object_catalog::store(
                            &identity.0,
                            &identity.1,
                            catalog,
                        );
                        state.palette_error = None;
                    }
                }
                Err(error) => {
                    state.palette_error = Some(format!(
                        "Object catalog could not be read: {}",
                        crate::overview::cross_tenant_compare::compare_error_message(&error)
                    ));
                }
            }
            rerank(state);
        });
    });
}

/// Object rows carry a placeholder `Destination::Table`, so the target is
/// recovered from the bounded catalog instead of trusting that destination.
fn object_target_for_item(state: &State, item: &Item) -> Option<ObjectTarget> {
    if !item.id.starts_with("obj:") {
        return None;
    }
    let profile = state.profile.as_deref()?;
    let database = state.database.as_deref()?;
    let catalog = schema_diagnostics::object_catalog::cached(profile, database)?;
    command_palette::object_catalog_items(profile, database, &catalog.objects)
        .into_iter()
        .find(|row| row.item.id == item.id)
        .map(|row| row.target)
}

fn select_table_destination(state: &mut State, table: Table, keep_open: bool) {
    if state.profile.as_deref() == Some(table.database.profile_id.as_str())
        && state.database.as_deref() == Some(table.database.name.as_str())
    {
        let already_retained =
            state.table.as_deref() == Some(table.name.as_str()) && state.has_page;
        if !already_retained {
            choose_table(state, table.name, false);
        }
    } else {
        open_table_destination(state, table);
    }
    if !keep_open {
        state.palette_dismiss();
    }
}

fn select_object_target(state: &mut State, target: ObjectTarget, keep_open: bool) {
    match target {
        ObjectTarget::Table { database, name } => {
            select_table_destination(state, Table { database, name }, keep_open);
            return;
        }
        ObjectTarget::Source {
            kind,
            schema,
            name,
            owner_table,
            qualified_name,
        } => {
            if kind == "TRIGGER" {
                let Some(table) = owner_table.filter(|table| !table.is_empty()) else {
                    state.status = "Unavailable: this trigger has no owner table.".into();
                    if !keep_open {
                        state.palette_dismiss();
                    }
                    return;
                };
                let (Some(profile), Some(database)) =
                    (state.profile.clone(), state.database.clone())
                else {
                    state.status = "Unavailable: select a connection and database first.".into();
                    if !keep_open {
                        state.palette_dismiss();
                    }
                    return;
                };
                let intent = schema_diagnostics::TriggerIntent::from_user_action();
                schema_diagnostics::request_triggers_for_target(
                    state, intent, profile, database, table,
                );
            } else {
                open_object_source(state, kind, schema, name, qualified_name);
            }
        }
    }
    if !keep_open {
        state.palette_dismiss();
    }
}

/// Opens the F-119 read-only viewer for a named object. Only views have a
/// definition reachable through the existing engine entry point; the bounded
/// name catalog carries no body for routines or events.
fn open_object_source(
    state: &mut State,
    kind: String,
    schema: String,
    name: String,
    qualified_name: String,
) {
    let (Some(profile), Some(database)) = (state.profile.clone(), state.database.clone()) else {
        state.status = "Unavailable: select a connection and database first.".into();
        return;
    };
    let identity = (profile.clone(), database.clone());
    let fetch_definition = kind == "VIEW";
    let generation = {
        let source = &mut state.overview.object_source;
        source.identity = Some(identity.clone());
        source.kind = kind;
        source.schema = schema;
        source.name = name.clone();
        source.qualified_name = qualified_name;
        source.source = None;
        source.error = None;
        source.loading = false;
        next_generation(&mut source.generation)
    };
    state.route = Route::Overview;
    if !fetch_definition {
        return;
    }
    let Some(engine) = state.engine.clone() else {
        state.overview.object_source.error =
            Some("Definition unavailable — the engine is not ready.".into());
        return;
    };
    let Some(handle) = ACTIVE_HANDLE.with(|h| h.lock().ok().and_then(|h| h.clone())) else {
        state.overview.object_source.error =
            Some("Definition unavailable — app handle is missing.".into());
        return;
    };
    state.overview.object_source.loading = true;
    std::thread::spawn(move || {
        let result = engine.create_table_sql(profile, database, name);
        handle.update(move |state, _| complete_object_source(state, identity, generation, result));
    });
}

fn complete_object_source(
    state: &mut State,
    identity: (String, String),
    generation: u64,
    result: Result<String, my_dbms_ffi::ExplorerError>,
) {
    let source = &mut state.overview.object_source;
    if source.generation != generation || source.identity.as_ref() != Some(&identity) {
        return;
    }
    source.loading = false;
    match result {
        Ok(sql) => {
            source.source = Some(sql);
            source.error = None;
        }
        Err(error) => {
            source.error = Some(format!(
                "Definition could not be read: {}",
                crate::overview::cross_tenant_compare::compare_error_message(&error)
            ));
        }
    }
}

impl CommandPaletteHost for State {
    fn palette_view_state(&self) -> &CommandPaletteViewState {
        &self.palette_ui
    }
    fn palette_view_state_mut(&mut self) -> &mut CommandPaletteViewState {
        &mut self.palette_ui
    }
    fn palette_layer(&self) -> &Layer {
        &self.palette_layer
    }
    fn palette_results(&self) -> &command_palette::RankedResults {
        &self.palette_results
    }
    fn palette_loading(&self) -> bool {
        self.palette_loading
    }
    fn palette_error(&self) -> Option<&str> {
        self.palette_error.as_deref()
    }
    fn palette_query_changed(&mut self) {
        let previous_layer = self.palette_layer.clone();
        rerank(self);
        if self.palette_layer != previous_layer {
            next_generation(&mut self.palette_generation);
            self.palette_loading = false;
            self.palette_error = None;
        }
        if let Layer::BrowseDatabases { profile_id } = self.palette_layer.clone() {
            load_database_catalog(self, profile_id, false);
        }
        if let Layer::BrowseTables { database } | Layer::Tables { database } =
            self.palette_layer.clone()
        {
            load_table_catalog(self, database, false);
        }
        if matches!(self.palette_layer, Layer::Objects) {
            load_object_catalog(self, false);
        }
    }
    fn palette_select(&mut self, item: Item, keep_open: bool, tx: &mut Tx) {
        if let Some(target) = object_target_for_item(self, &item) {
            select_object_target(self, target, keep_open);
            return;
        }
        match item.destination {
            Destination::Connection(profile) => {
                switch_layer(
                    self,
                    Layer::BrowseDatabases {
                        profile_id: profile.id.clone(),
                    },
                );
                self.palette_ui.query.replace_text("");
                self.palette_error = None;
                rerank(self);
                load_database_catalog(self, profile.id, false);
            }
            Destination::Database(database) => match self.palette_layer {
                Layer::BrowseDatabases { .. } => {
                    switch_layer(
                        self,
                        Layer::BrowseTables {
                            database: database.clone(),
                        },
                    );
                    self.palette_ui.query.replace_text("");
                    rerank(self);
                    load_table_catalog(self, database, false);
                }
                Layer::Databases
                    if self.profile.as_deref() == Some(database.profile_id.as_str()) =>
                {
                    choose_database(self, database.name);
                    self.palette_open = keep_open;
                }
                _ => {
                    self.status =
                        "Unavailable: this database belongs to a different active connection."
                            .into()
                }
            },
            Destination::Table(table) | Destination::RecentDestination { table, .. } => {
                select_table_destination(self, table, keep_open)
            }
            Destination::Action(action) => match action {
                Action::BrowseTable => {
                    switch_layer(self, Layer::Connections);
                    self.palette_ui.query.replace_text("");
                    rerank(self);
                }
                Action::RecentTables => {
                    switch_layer(self, Layer::RecentTables);
                    self.palette_ui.query.replace_text("");
                    rerank(self);
                }
                Action::ChangeDatabase => {
                    if let Some(profile_id) = self.profile.clone() {
                        switch_layer(self, Layer::Databases);
                        self.palette_ui.query.replace_text("");
                        rerank(self);
                        load_database_catalog(self, profile_id, false);
                    } else {
                        self.status =
                            "Unavailable: select a connection before changing databases.".into();
                    }
                }
                Action::ChangeTable => {
                    if let (Some(profile_id), Some(name)) =
                        (self.profile.clone(), self.database.clone())
                    {
                        let database = Database { profile_id, name };
                        switch_layer(
                            self,
                            Layer::Tables {
                                database: database.clone(),
                            },
                        );
                        self.palette_ui.query.replace_text("");
                        rerank(self);
                        load_table_catalog(self, database, false);
                    } else {
                        self.status =
                            "Unavailable: select a database before changing tables.".into();
                    }
                }
                Action::PreviousTable => {
                    self.palette_dismiss();
                    crate::table_sidebar_navigation::step_table(self, false);
                }
                Action::NextTable => {
                    self.palette_dismiss();
                    crate::table_sidebar_navigation::step_table(self, true);
                }
                Action::RefreshPage => {
                    if let Some(table) = self.table.clone() {
                        choose_table(self, table, true);
                    } else {
                        self.status = "Unavailable: no table is open.".into();
                    }
                }
                Action::ReloadTables => {
                    if self.database.is_some() {
                        refresh_table_catalog(self);
                    } else {
                        self.status = "Unavailable: no database is open.".into();
                    }
                }
                Action::RefreshDatabaseCatalog => {
                    if let Some(profile) = self.profile.clone() {
                        load_database_catalog(self, profile, true);
                    } else {
                        self.status = "Unavailable: no connection is selected.".into();
                    }
                }
                Action::AddFilter => {
                    self.palette_dismiss();
                    if self.table.is_some() {
                        crate::expand_filter_editor(self);
                    } else {
                        self.status = "Unavailable: no table is open.".into();
                    }
                }
                Action::ClearFilters => {
                    self.browse.filters.clear();
                    self.filter_editor
                        .install_applied(&self.grid.column_metadata(), &[]);
                    self.browse.filter_draft = self.filter_editor.draft_rows();
                    self.filter_value.replace_text("");
                    self.filter_column = None;
                    self.browse.offset = 0;
                    if self.table.is_some() {
                        request_table_page(self, true, None);
                    } else {
                        self.status = "Unavailable: no table is open.".into();
                    }
                }
                Action::OpenSettings => {
                    self.palette_dismiss();
                    show_settings(self, tx);
                }
                Action::DuplicateTab => {
                    self.palette_dismiss();
                    tabs_host::duplicate(self);
                }
                Action::NewTab => {
                    self.palette_dismiss();
                    tabs_host::add(self);
                }
                Action::ExportTable => {
                    self.palette_dismiss();
                    complete_table_export_dispatch::open(self);
                }
                Action::ProfileColumnData => {
                    self.palette_dismiss();
                    crate::overview::data_quality::open(
                        self,
                        crate::overview::data_quality::DataQualityIntent::from_user_action(),
                    );
                }
                Action::OpenDiagnostics => {
                    self.palette_dismiss();
                    if self.route != Route::Diagnostics {
                        open_diagnostics(self, tx);
                    }
                }
                Action::RefreshObjectCatalog => load_object_catalog(self, true),
                Action::OpenDatabaseChooser => {
                    self.palette_dismiss();
                    if self.profile.is_some() {
                        self.profile_select_open = false;
                        self.database_dropdown_open = false;
                        self.database_select_open = true;
                        self.database_search.focused = true;
                        self.database_chooser_highlight = self.database.clone();
                    } else {
                        self.status = "Unavailable: select a connection first.".into();
                    }
                }
                Action::Reconnect => {
                    self.palette_dismiss();
                    if let Some(profile_id) = self.profile.clone() {
                        crate::profile_actions_host::reconnect_profile(self, &profile_id);
                    } else {
                        self.status = "Unavailable: select a connection first.".into();
                    }
                }
                Action::ToggleInspector => {
                    self.palette_dismiss();
                    crate::toggle_row_inspector(self);
                }
                Action::CompareDatabases => {
                    self.palette_dismiss();
                    if self.database.is_some() {
                        crate::overview::cross_tenant_compare::open(
                            self,
                            crate::overview::cross_tenant_compare::CompareIntent::from_user_action(
                            ),
                        );
                    } else {
                        self.status = "Unavailable: select a database first.".into();
                    }
                }
                Action::ScanSchema => {
                    self.palette_dismiss();
                    schema_diagnostics::request(
                        self,
                        schema_diagnostics::ScanIntent::from_user_action(),
                    );
                }
                Action::OpenCheatSheet => {
                    self.palette_dismiss();
                    self.cheat_sheet_open = true;
                }
                Action::Back => {
                    self.palette_dismiss();
                    step_table_history(self, false);
                }
                Action::Forward => {
                    self.palette_dismiss();
                    step_table_history(self, true);
                }
            },
            Destination::Tab { context_id, .. } => {
                tabs_host::select(self, &context_id, tx);
                if !keep_open {
                    self.palette_dismiss();
                }
            }
            Destination::SavedSnippet { sql, .. } => {
                self.palette_dismiss();
                super::show_sql(self, tx);
                crate::query::query_view::run_snippet_sql(self, sql);
            }
            Destination::LoadDatabaseCatalog { profile_id } => {
                load_database_catalog(self, profile_id, false)
            }
            Destination::LoadTableCatalog(database) => load_table_catalog(self, database, false),
        }
    }
    fn palette_back(&mut self) -> bool {
        if let Some(layer) = Query::exit(&self.palette_layer) {
            switch_layer(self, layer);
            self.palette_ui.query.replace_text("");
            self.palette_error = None;
            rerank(self);
            true
        } else {
            false
        }
    }
    fn palette_dismiss(&mut self) {
        self.palette_open = false;
        self.palette_loading = false;
        next_generation(&mut self.palette_generation);
        self.palette_layer = Layer::Default;
        self.palette_error = None;
        self.palette_results = command_palette::RankedResults::default();
        self.palette_ui.query.replace_text("");
    }
    fn palette_refresh(&mut self) {
        match self.palette_layer.clone() {
            Layer::BrowseDatabases { profile_id } => load_database_catalog(self, profile_id, true),
            Layer::Databases => {
                if let Some(profile_id) = self.profile.clone() {
                    load_database_catalog(self, profile_id, true);
                }
            }
            Layer::BrowseTables { database } | Layer::Tables { database } => {
                load_table_catalog(self, database, true)
            }
            Layer::Objects => load_object_catalog(self, true),
            _ => {}
        }
    }
}

/// Quick Jump is a new-tab action in Swift. Tab creation owns source-state
/// snapshotting; after it succeeds, install the destination context directly
/// because the palette already validated its profile/database/table catalog.
fn open_table_destination(state: &mut State, table: Table) {
    if !state
        .profiles
        .iter()
        .any(|profile| profile.id == table.database.profile_id)
    {
        state.status = "Unavailable: this connection profile no longer exists.".into();
        return;
    }

    let previous_tab = tabs_host::active_tab_id(state);
    tabs_host::add(state);
    if tabs_host::active_tab_id(state) == previous_tab {
        // Match Swift's bounded-tab fallback: when full, reuse the active tab.
        state.status = "Tab limit reached; opening this table in the current tab.".into();
    }

    super::invalidate_query_context(state);
    super::next_generation(&mut state.database_catalog_generation);
    super::next_generation(&mut state.table_catalog_generation);
    state.profile = Some(table.database.profile_id);
    state.database = Some(table.database.name);
    state.table = None;
    state.has_page = false;
    state.grid_has_more = false;
    state.grid = grid::GridState::default();
    state.grid_key = None;
    state.browse = browse::BrowseState::default();
    state.filter_editor = filter_editor::FilterEditorModel::default();
    state.filter_editor_key = None;
    state.inspector = None;
    state.loading = false;
    state.error = None;
    super::choose_table(state, table.name, false);
}

/// A return intent belongs to one accepted page request in one tab session.
#[derive(Clone)]
pub(super) struct PendingScratchpadReturn {
    entry: ScratchpadEntry,
    tab: String,
    session: String,
    generation: u64,
}

pub(super) fn apply_pending_scratchpad_return(
    state: &mut State,
    tab: &str,
    session: &str,
    profile: &str,
    database: &str,
    table: &str,
    generation: u64,
) {
    let Some(pending) = state.pending_scratchpad_return.as_ref() else {
        return;
    };
    if pending.tab != tab || pending.session != session || pending.generation != generation {
        return;
    }
    if pending.entry.provenance.profile_id != profile
        || pending.entry.provenance.database_name != database
        || pending.entry.table_name != table
        || tabs_host::active_tab_id(state) != tab
        || tabs_host::active_session_id(state) != session
        || state.page_generation != generation
        || !state.has_page
    {
        return;
    }
    let entry = state.pending_scratchpad_return.take().unwrap().entry;
    ScratchpadHost::scratchpad_navigate(state, entry);
}

impl ScratchpadHost for State {
    fn scratchpad(&self) -> &InvestigationScratchpad {
        &self.scratchpad
    }
    fn scratchpad_panel_state(&self) -> &ScratchpadPanelState {
        &self.scratchpad_ui
    }
    fn scratchpad_panel_state_mut(&mut self) -> &mut ScratchpadPanelState {
        &mut self.scratchpad_ui
    }
    fn scratchpad_remove_entry(&mut self, id: ScratchpadEntryId) {
        self.scratchpad.remove(id);
    }
    fn scratchpad_clear_all(&mut self) {
        self.scratchpad.clear();
    }
    fn scratchpad_navigate(&mut self, entry: ScratchpadEntry) {
        self.pending_scratchpad_return = None;
        if entry.sql_result_source {
            let columns = self
                .query_grid
                .column_metadata()
                .iter()
                .map(|column| column.name.clone())
                .collect::<Vec<_>>();
            let rows = (0..self.query_grid.row_count())
                .map(|row| {
                    (0..self.query_grid.column_count())
                        .map(|column| {
                            self.query_grid
                                .raw_cell_value(row, column)
                                .map(str::to_owned)
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let identity = entry.sql_result_identity();
            let row = scratchpad::locate_sql_result_row(
                &entry,
                self.profile.as_deref(),
                self.database.as_deref(),
                &columns,
                &rows,
            );
            match (identity, row) {
                (Some(_), Some(row)) => {
                    if let Some(id) = self.query_grid.row_identity_at(row).map(str::to_owned) {
                        self.query_grid.table_state_mut().select(id);
                        query::query_view::inspect_query_row::<State>(
                            self,
                            row,
                            &mut Tx::default(),
                        );
                        self.route = Route::Sql;
                        self.status =
                            "Returned to captured SQL result row in retained results".into();
                        return;
                    }
                }
                (None, _) => {
                    self.status = "This SQL result capture has no primary key; the exact row cannot be found again.".into();
                    return;
                }
                (Some(identity), None) => {
                    self.status = if self.profile.as_deref() != Some(identity.profile_id.as_str())
                        || self.database.as_deref() != Some(identity.database_name.as_str())
                    {
                        format!(
                            "Switch to {}/{} to return to this SQL result row.",
                            identity.profile_id, identity.database_name
                        )
                    } else {
                        "The captured SQL result row is no longer in the retained results. Rerun the query to bring it back.".into()
                    };
                    return;
                }
            }
        }
        let target_tab = self.tabs.as_ref().and_then(|tabs| {
            tabs.tabs()
                .iter()
                .find(|tab| {
                    tab.identity.profile_id.as_deref() == Some(entry.provenance.profile_id.as_str())
                        && tab.identity.database.as_deref()
                            == Some(entry.provenance.database_name.as_str())
                        && tab.identity.table.as_deref() == Some(entry.table_name.as_str())
                })
                .or_else(|| {
                    tabs.tabs().iter().find(|tab| {
                        tab.identity.profile_id.as_deref()
                            == Some(entry.provenance.profile_id.as_str())
                            && tab.identity.database.as_deref()
                                == Some(entry.provenance.database_name.as_str())
                    })
                })
        });
        if let Some(target_tab) = target_tab {
            if target_tab.id != tabs_host::active_tab_id(self) {
                let id = target_tab.id.clone();
                tabs_host::select_without_focus(self, &id);
            }
        }
        let matching_context = self.profile.as_deref()
            == Some(entry.provenance.profile_id.as_str())
            && self.database.as_deref() == Some(entry.provenance.database_name.as_str());
        if matching_context && self.table.as_deref() != Some(entry.table_name.as_str()) {
            super::choose_table(self, entry.table_name.clone(), false);
        }
        if matching_context && !self.has_page {
            self.pending_scratchpad_return = Some(PendingScratchpadReturn {
                entry,
                tab: tabs_host::active_tab_id(self),
                session: tabs_host::active_session_id(self),
                generation: self.page_generation,
            });
            self.status = "Returning to captured row…".into();
            return;
        }
        if self.profile.as_deref() != Some(entry.provenance.profile_id.as_str())
            || self.database.as_deref() != Some(entry.provenance.database_name.as_str())
            || self.table.as_deref() != Some(entry.table_name.as_str())
            || !self.has_page
        {
            self.status = if entry.provenance.primary_key_values.is_empty() {
                "This capture has no primary key; row navigation is unavailable.".into()
            } else {
                "Unavailable: the captured table page is not retained in this Rune workspace."
                    .into()
            };
            return;
        }
        let columns = self
            .grid
            .column_metadata()
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let rows = (0..self.grid.row_count())
            .map(|row| {
                (0..self.grid.column_count())
                    .map(|column| self.grid.raw_cell_value(row, column).map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        match scratchpad::locate_row(
            &entry,
            self.table.as_deref().unwrap_or_default(),
            &columns,
            &rows,
        ) {
            ScratchpadRowLocation::SelectedRow(row) => {
                if let Some(id) = self.grid.row_identity_at(row).map(str::to_owned) {
                    self.grid.table_state_mut().select(id);
                    self.inspector = grid::inspector::inspect_row(&self.grid, row);
                    self.status = "Returned to captured row in retained page".into();
                }
            }
            ScratchpadRowLocation::PrimaryKeyFilters(keys) => {
                self.install_scratchpad_filter_keys(keys);
                self.status = "Primary key filters ready; apply them to locate the row.".into();
            }
            ScratchpadRowLocation::Unlocatable => {
                self.status =
                    "This capture has no primary key; row navigation is unavailable.".into()
            }
        }
    }
    fn scratchpad_close(&mut self) {
        self.scratchpad_open = false;
    }
}

impl State {
    fn install_scratchpad_filter_keys(&mut self, keys: Vec<scratchpad::ScratchpadPrimaryKeyValue>) {
        let key_columns = keys
            .iter()
            .map(|key| key.column.clone())
            .collect::<Vec<_>>();
        let mut filters = keys
            .into_iter()
            .map(|key| TableFilterInput {
                column: key.column,
                operator: TableFilterOperator::Equal,
                value: Some(key.value),
                second_value: None,
            })
            .collect::<Vec<_>>();
        // Match Swift: primary-key equalities lead, then any active filter on a
        // column that a key already covers is dropped and the rest are kept.
        filters.extend(
            self.browse
                .filters
                .iter()
                .filter(|f| !key_columns.iter().any(|column| column == &f.column))
                .cloned(),
        );
        self.browse.filters = filters;
        self.filter_editor
            .install_applied(&self.grid.column_metadata(), &self.browse.filters);
        self.browse.filter_draft = self.filter_editor.draft_rows();
        self.filter_column = self.browse.filters.first().map(|f| f.column.clone());
        self.filter_value.replace_text(
            self.browse
                .filters
                .first()
                .and_then(|f| f.value.clone())
                .unwrap_or_default(),
        );
        self.browse.offset = 0;
        if self.table.is_some() {
            crate::request_table_page(self, true, None);
        }
    }
}

pub(super) fn capture_cell(state: &mut State, row: usize, column: usize) {
    let (Some(profile_id), Some(database_name), Some(table_name)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        state.status = "Unavailable: raw cell source is no longer present.".into();
        return;
    };
    if row >= state.grid.row_count() || column >= state.grid.column_count() {
        state.status = "Unavailable: raw cell source is no longer present.".into();
        return;
    }
    if state.grid.cell_is_truncated(row, column) {
        state.status = "Unavailable: this cell is only a truncated preview.".into();
        return;
    }
    let metadata = state.grid.column_metadata();
    let Some(column_name) = metadata.get(column).map(|column| column.name.clone()) else {
        return;
    };
    let keys = metadata
        .iter()
        .enumerate()
        .filter(|(_, column)| column.column_key == "PRI")
        .map(|(index, column)| (index, column.name.clone()))
        .collect::<Vec<_>>();
    let row_values = (0..state.grid.column_count())
        .map(|index| state.grid.raw_cell_value(row, index).map(str::to_owned))
        .collect::<Vec<_>>();
    let entry = ScratchpadEntry::capture(
        table_name,
        column_name,
        state.grid.raw_cell_value(row, column),
        profile_id,
        database_name,
        &keys,
        &row_values,
    );
    state.scratchpad.add(entry);
    state.status = "Cell added to scratchpad".into();
}

/// Capture a complete inspector value while leaving the immutable grid preview untouched.
pub(super) fn capture_inspector_cell(state: &mut State, row: usize, column: usize) {
    // Complete retained cells do not depend on a full-value worker being polled.
    // Still require the inspector to own this exact row before using the grid.
    if !state.grid.cell_is_truncated(row, column)
        && state.inspector.as_ref().is_some_and(|inspector| {
            inspector.row_index == row
                && state.grid.row_identity_at(row) == Some(inspector.row_identity.as_str())
        })
    {
        capture_cell(state, row, column);
        return;
    }
    let Some(inspector) = state.inspector.as_ref().filter(|i| {
        i.row_index == row
            && state.grid.row_identity_at(row) == Some(i.row_identity.as_str())
            && inspector_dispatch::values_current(state)
    }) else {
        state.status = "Unavailable: resolved inspector value is no longer current.".into();
        return;
    };
    let Some(cell) = inspector.cells.get(column).filter(|c| !c.truncated) else {
        state.status = "Unavailable: resolved inspector value is no longer current.".into();
        return;
    };
    let (Some(profile_id), Some(database_name), Some(table_name)) = (
        state.profile.clone(),
        state.database.clone(),
        state.table.clone(),
    ) else {
        return;
    };
    let metadata = state.grid.column_metadata();
    let keys = metadata
        .iter()
        .enumerate()
        .filter(|(_, c)| c.column_key == "PRI")
        .map(|(i, c)| (i, c.name.clone()))
        .collect::<Vec<_>>();
    let values = inspector
        .cells
        .iter()
        .map(|c| c.value.clone())
        .collect::<Vec<_>>();
    if keys
        .iter()
        .any(|(i, _)| inspector.cells.get(*i).is_none_or(|c| c.truncated))
    {
        state.status = "Unavailable: primary key value is incomplete.".into();
        return;
    }
    let entry = ScratchpadEntry::capture(
        table_name,
        cell.column_name.clone(),
        cell.value.as_deref(),
        profile_id,
        database_name,
        &keys,
        &values,
    );
    state.scratchpad.add(entry);
    state.status = "Cell added to scratchpad".into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use my_dbms_ffi::object_search::{ObjectCatalog, ObjectRecord};

    fn object_record(kind: &str, name: &str, owner: Option<&str>) -> ObjectRecord {
        ObjectRecord {
            kind: kind.into(),
            schema: "tenant".into(),
            name: name.into(),
            owner_table: owner.map(str::to_owned),
            qualified_name: format!("`tenant`.`{name}`"),
        }
    }

    fn find_object_item(state: &State, title: &str) -> Item {
        candidates(state)
            .into_iter()
            .find(|item| item.title == title)
            .unwrap()
    }

    #[test]
    fn object_catalog_palette_lists_and_dispatches_every_target_kind() {
        schema_diagnostics::object_catalog::invalidate();
        let mut state = State::default();
        state.profile = Some("obj-wiring-profile".into());
        state.database = Some("tenant".into());
        state.table = Some("events".into());
        state.has_page = true;
        state.palette_layer = Layer::Objects;
        state.palette_open = true;
        schema_diagnostics::object_catalog::store(
            "obj-wiring-profile",
            "tenant",
            ObjectCatalog {
                objects: vec![
                    object_record("TABLE", "events", None),
                    object_record("TRIGGER", "trg_audit", Some("events")),
                    object_record("ROUTINE", "calculate_tax", None),
                ],
                ..ObjectCatalog::default()
            },
        );

        let items = candidates(&state);
        assert_eq!(items.len(), 4, "explicit refresh plus three objects");
        assert!(items.iter().any(|item| {
            matches!(
                item.destination,
                Destination::Action(Action::RefreshObjectCatalog)
            )
        }));
        assert!(items.iter().any(|item| item.title == "events"));

        // A table result uses the existing retained-page path.
        let item = find_object_item(&state, "events");
        CommandPaletteHost::palette_select(&mut state, item, false, &mut Tx::default());
        assert_eq!(state.table.as_deref(), Some("events"));
        assert!(
            !state.palette_open,
            "selection dismisses an unpinned palette"
        );

        // A trigger routes to the F-119 read-only viewer, ignoring the
        // placeholder Destination::Table carried by the catalog row.
        state.palette_open = true;
        state.palette_layer = Layer::Objects;
        let item = find_object_item(&state, "trg_audit");
        CommandPaletteHost::palette_select(&mut state, item, false, &mut Tx::default());
        assert_eq!(state.route, Route::Overview);
        assert_eq!(
            state.overview.triggers.identity,
            Some((
                "obj-wiring-profile".into(),
                "tenant".into(),
                "events".into()
            ))
        );

        // Other source objects open the read-only object-source viewer.
        state.palette_open = true;
        state.palette_layer = Layer::Objects;
        let item = find_object_item(&state, "calculate_tax");
        CommandPaletteHost::palette_select(&mut state, item, false, &mut Tx::default());
        assert_eq!(state.route, Route::Overview);
        assert_eq!(state.overview.object_source.kind, "ROUTINE");
        assert_eq!(state.overview.object_source.name, "calculate_tax");
        assert_eq!(state.overview.object_source.source, None);
        assert_eq!(
            state.overview.object_source.identity,
            Some(("obj-wiring-profile".into(), "tenant".into()))
        );
        schema_diagnostics::object_catalog::invalidate();
    }

    #[test]
    fn palette_catalog_success_clears_stale_browse_error_and_restores_connection_health() {
        let mut state = State::default();
        state.palette_layer = Layer::Default;
        state.profile = Some("fixture-profile".into());
        state.database_catalog_error = Some("stale browse chooser error".into());
        state.set_connection_status(ConnectionStatus::Failed);
        state.palette_loading = true;
        state.palette_error = Some("stale palette error".into());

        apply_database_catalog_result(&mut state, "fixture-profile", Ok(vec!["db_one".into()]));

        assert!(
            state.database_catalog_error.is_none(),
            "a palette catalog success clears the stale browse chooser banner"
        );
        assert_eq!(state.connection_status, ConnectionStatus::Connected);
        assert!(state.palette_error.is_none());
        assert!(!state.palette_loading);
        assert_eq!(state.databases, vec!["db_one".to_owned()]);
    }

    #[test]
    fn palette_catalog_for_another_profile_leaves_active_connection_state_untouched() {
        let mut state = State::default();
        state.palette_layer = Layer::Default;
        state.profile = Some("active-profile".into());
        state.database_catalog_error = Some("active chooser error".into());
        state.set_connection_status(ConnectionStatus::Failed);
        state.palette_loading = true;

        apply_database_catalog_result(&mut state, "other-profile", Ok(vec!["db".into()]));

        assert_eq!(
            state.database_catalog_error.as_deref(),
            Some("active chooser error"),
            "another profile's catalog must not clear the active chooser banner"
        );
        assert_eq!(state.connection_status, ConnectionStatus::Failed);
        assert!(state
            .palette_database_catalogs
            .contains_key("other-profile"));
        assert!(!state.palette_loading);
    }

    #[test]
    fn palette_finds_a_snippet_by_name_and_selecting_it_uses_the_validated_path() {
        let mut state = State::default();
        super::super::fixture_sql_scene(&mut state);
        state.palette_layer = Layer::Default;
        state.saved_snippets = vec![my_dbms_ffi::SavedSnippetRecord {
            id: "s1".into(),
            name: "Slow orders".into(),
            sql: "SELECT * FROM orders WHERE total > 1000;".into(),
        }];
        state.palette_ui.query.text = "slow ord".into();
        rerank(&mut state);
        let item = state
            .palette_results
            .items
            .iter()
            .find(|item| matches!(item.destination, Destination::SavedSnippet { .. }))
            .expect("snippet candidate")
            .clone();
        assert_eq!(item.title, "Slow orders");
        assert_eq!(item.id, "snippet:s1");

        CommandPaletteHost::palette_select(&mut state, item, false, &mut Tx::default());
        assert!(!state.palette_open);
        assert_eq!(state.route, super::super::Route::Sql);
        assert_eq!(
            state.query_model.editor.text, "SELECT * FROM orders WHERE total > 1000;",
            "exact snippet SQL is loaded into the console"
        );
        assert_eq!(
            state.query_model.controller.last_dispatched_sql(),
            Some("SELECT * FROM orders WHERE total > 1000"),
            "only the validated single statement is dispatched; the controller \
             keeps the dispatch truth even when an undispatched run clears UI copy"
        );
    }

    #[test]
    fn palette_candidates_are_prepared_once_per_layer_catalog_and_pin_revision() {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.database = Some("d".into());
        state.tables = vec!["events".into(), "orders".into()];
        state.tables_revision = state.tables_revision.wrapping_add(1);
        state.palette_layer = Layer::Default;

        let (first, pins) = cached_candidates(&mut state);
        let (second, _) = cached_candidates(&mut state);
        assert!(
            Rc::ptr_eq(&first, &second),
            "keystrokes reuse prepared rows"
        );
        assert!(pins.is_empty());

        // A catalog change invalidates the prepared rows.
        state.tables.push("payments".into());
        state.tables_revision = state.tables_revision.wrapping_add(1);
        let (third, _) = cached_candidates(&mut state);
        assert!(!Rc::ptr_eq(&first, &third));

        // So does a layer change.
        state.palette_layer = Layer::Actions;
        let (actions, _) = cached_candidates(&mut state);
        assert!(!Rc::ptr_eq(&third, &actions));

        // And a pin change, even though the catalog is untouched.
        state.pinned_tables.push(my_dbms_ffi::PinnedTableRecord {
            profile_id: "p".into(),
            database_name: "d".into(),
            table_name: "events".into(),
        });
        let (pinned, pinned_ids) = cached_candidates(&mut state);
        assert!(!Rc::ptr_eq(&actions, &pinned));
        assert!(pinned_ids.contains("table:p:d:events"));
    }

    #[test]
    fn palette_keystroke_reranks_without_rebuilding_or_repreparing_rows() {
        let mut state = State::default();
        state.profile = Some("p".into());
        state.database = Some("d".into());
        state.tables = (0..5_000)
            .map(|index| format!("table_{index:05}"))
            .collect();
        state.tables_revision = state.tables_revision.wrapping_add(1);
        state.palette_layer = Layer::Default;
        state.palette_ui.query.replace_text("table_1");
        rerank(&mut state);

        state.palette_ui.query.replace_text("table_12");
        let (_, allocations) = crate::test_alloc::count(|| rerank(&mut state));
        // Ranking prepared rows costs the query split plus the capped result
        // clones; rebuilding and re-lowercasing 5k rows was ~80k allocations.
        assert!(
            allocations < 2_000,
            "{allocations} allocations for one keystroke over 5k items"
        );
    }

    #[test]
    fn palette_catalog_failure_keeps_browse_error_and_connection_health() {
        let mut state = State::default();
        state.palette_layer = Layer::Default;
        state.profile = Some("fixture-profile".into());
        state.database_catalog_error = Some("browse chooser error".into());
        state.set_connection_status(ConnectionStatus::Failed);
        state.palette_loading = true;

        apply_database_catalog_result(&mut state, "fixture-profile", Err("catalog failed".into()));

        assert_eq!(state.palette_error.as_deref(), Some("catalog failed"));
        assert_eq!(
            state.database_catalog_error.as_deref(),
            Some("browse chooser error")
        );
        assert_eq!(state.connection_status, ConnectionStatus::Failed);
        assert!(!state.palette_loading);
    }

    fn resolved_inspector(state: &mut State, value: Option<&str>) {
        super::super::fixture_inspector_scene(state);
        inspector_dispatch::poll(state);
        let inspector = state.inspector.as_mut().unwrap();
        let cell = &mut inspector.cells[4];
        cell.value = value.map(str::to_owned);
        cell.rendered_value = cell.value.clone();
        cell.truncated = false;
    }

    #[test]
    fn mounted_palette_tab_keeps_palette_open_and_chains_selection() {
        use rune::{Env, Key, KeyEvent, Runtime};
        use rune_kit::Kit;

        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        state.profile = Some("fixture-profile".into());
        state.databases = vec!["other_database".into()];
        show_palette(&mut state);

        // Drive the real host into the layer whose selection assigns
        // `palette_open = keep_open` (Destination::Database in Layer::Databases).
        state.palette_layer = Layer::Databases;
        state.palette_ui.query.replace_text("db:");
        rerank(&mut state);
        assert_eq!(state.palette_layer, Layer::Databases);
        assert_eq!(
            state.palette_results.items[0].title, "other_database",
            "the database destination must be highlighted first"
        );

        let mut runtime = Runtime::new(
            state,
            |host, cx| crate::command_palette_view::view(host, cx, &Kit::neutral(true)),
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        runtime.key(KeyEvent {
            key: Key::Tab,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);

        assert!(
            runtime.state.palette_open,
            "Tab (keep_open) must leave the palette open through the real host"
        );
        assert_eq!(
            runtime.state.database.as_deref(),
            Some("other_database"),
            "Tab must chain the highlighted database selection through the real host"
        );

        runtime.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        runtime.frame(1.0 / 60.0);
        assert!(
            !runtime.state.palette_open,
            "the chained Enter selection (keep_open = false) must dismiss the palette"
        );
    }

    #[test]
    fn inspector_add_captures_resolved_raw_json_and_distinguishes_nulls() {
        for (value, is_null, expected) in [
            (
                Some(" {\"b\": 2, \"a\": 1} "),
                false,
                " {\"b\": 2, \"a\": 1} ",
            ),
            (Some("NULL"), false, "NULL"),
            (None, true, ""),
        ] {
            let mut state = State::default();
            resolved_inspector(&mut state, value);
            let preview = state.grid.raw_cell_value(2, 4).map(str::to_owned);
            capture_inspector_cell(&mut state, 2, 4);
            let entry = &state.scratchpad.entries()[0];
            assert_eq!(entry.value, expected);
            assert_eq!(entry.is_null_value, is_null);
            assert_eq!(state.grid.raw_cell_value(2, 4), preview.as_deref());
            assert!(state.grid.cell_is_truncated(2, 4));
        }
    }

    #[test]
    fn inspector_add_rejects_stale_row_context_and_incomplete_primary_keys() {
        for change in 0..4 {
            let mut state = State::default();
            resolved_inspector(&mut state, Some("complete"));
            match change {
                0 => state.inspector.as_mut().unwrap().row_index = 1,
                1 => state.inspector.as_mut().unwrap().row_identity = "stale-row".into(),
                2 => state.page_generation += 1,
                _ => state.inspector.as_mut().unwrap().cells[0].truncated = true,
            }
            capture_inspector_cell(&mut state, 2, 4);
            assert!(state.scratchpad.is_empty(), "change {change}");
        }
        let mut state = State::default();
        resolved_inspector(&mut state, Some("complete"));
        state.inspector.as_mut().unwrap().cells[4].truncated = true;
        capture_inspector_cell(&mut state, 2, 4);
        assert!(state.scratchpad.is_empty());
    }

    #[test]
    fn palette_lists_open_tabs_and_selecting_one_activates_it() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.profile = Some("fixture-profile".into());
        state.database = Some("fixture_database".into());
        state.table = Some("fixture_events".into());
        tabs_host::navigation_changed(&mut state);
        let first_tab = tabs_host::active_tab_id(&state);

        tabs_host::add(&mut state);
        state.profile = Some("fixture-profile".into());
        state.database = Some("other_database".into());
        state.table = Some("other_table".into());
        tabs_host::navigation_changed(&mut state);
        let second_tab = tabs_host::active_tab_id(&state);
        assert_ne!(first_tab, second_tab);

        show_palette(&mut state);
        let tab_destinations = state
            .palette_results
            .items
            .iter()
            .filter_map(|item| match &item.destination {
                Destination::Tab { context_id, title } => Some((context_id.clone(), title.clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(tab_destinations.len(), 2);
        assert!(tab_destinations.iter().any(|(id, _)| id == &first_tab));
        assert!(tab_destinations.iter().any(|(id, _)| id == &second_tab));
        assert!(tab_destinations
            .iter()
            .all(|(_, title)| title.contains("Fixture connection")));

        let first_item = state
            .palette_results
            .items
            .iter()
            .find(|item| matches!(&item.destination, Destination::Tab { context_id, .. } if context_id == &first_tab))
            .unwrap()
            .clone();
        CommandPaletteHost::palette_select(&mut state, first_item, false, &mut Tx::default());
        assert_eq!(tabs_host::active_tab_id(&state), first_tab);
        assert_eq!(state.database.as_deref(), Some("fixture_database"));
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        assert!(!state.palette_open);

        // keep_open leaves the palette up while still activating the target.
        show_palette(&mut state);
        let second_item = state
            .palette_results
            .items
            .iter()
            .find(|item| matches!(&item.destination, Destination::Tab { context_id, .. } if context_id == &second_tab))
            .unwrap()
            .clone();
        CommandPaletteHost::palette_select(&mut state, second_item, true, &mut Tx::default());
        assert_eq!(tabs_host::active_tab_id(&state), second_tab);
        assert!(state.palette_open);
    }

    #[test]
    fn palette_cross_context_open_keeps_source_tab_sql_filter_and_selection() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        tabs_host::navigation_changed(&mut state);
        let source_tab = tabs_host::active_tab_id(&state);
        state.query_model.editor.text = "SELECT source draft".into();
        let columns = state.grid.column_metadata();
        let selected_row = state.grid.row_identity_at(2).unwrap().to_owned();
        state.grid.table_state_mut().select(selected_row.clone());
        state.browse.filters = vec![TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("3".into()),
            second_value: None,
        }];
        state
            .filter_editor
            .install_applied(&columns, &state.browse.filters);

        let mut second_profile = state.profiles[0].clone();
        second_profile.id = "fixture-profile-02".into();
        second_profile.name = "Other fixture connection".into();
        state.profiles.push(second_profile);
        let destination = Table {
            database: Database {
                profile_id: "fixture-profile-02".into(),
                name: "other_database".into(),
            },
            name: "other_table".into(),
        };
        CommandPaletteHost::palette_select(
            &mut state,
            Item::table(destination, "table:", None),
            false,
            &mut Tx::default(),
        );

        assert_eq!(state.tabs.as_ref().unwrap().tabs().len(), 2);
        assert_ne!(tabs_host::active_tab_id(&state), source_tab);
        let source = state
            .tabs
            .as_ref()
            .unwrap()
            .tabs()
            .iter()
            .find(|tab| tab.id == source_tab)
            .unwrap();
        assert_eq!(source.sql, "SELECT source draft");
        let key = format!(
            "{}:{}",
            source_tab,
            super::super::grid_table_key("fixture-profile", "fixture_database", "fixture_events")
        );
        let retained = state.ui_sessions.get(&key);
        assert_eq!(
            retained.filters,
            vec![TableFilterInput {
                column: "id".into(),
                operator: TableFilterOperator::Equal,
                value: Some("3".into()),
                second_value: None,
            }]
        );
        assert_eq!(
            retained.selected_row.as_deref(),
            Some(selected_row.as_str())
        );
        assert_eq!(source.identity.table.as_deref(), Some("fixture_events"));
    }

    #[test]
    fn scratchpad_pending_return_waits_for_exact_page_and_preserves_newer_intent() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            None,
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into()), (1, "event".into())],
            &[Some("3".into()), Some("invoice.created".into()), None],
        );
        state.has_page = false;
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        assert!(state.pending_scratchpad_return.is_some());
        let tab = tabs_host::active_tab_id(&state);
        let session = tabs_host::active_session_id(&state);
        let generation = state.page_generation;
        state.has_page = true;
        apply_pending_scratchpad_return(
            &mut state,
            &tab,
            &session,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            generation.wrapping_add(1),
        );
        assert!(state.pending_scratchpad_return.is_some());
        apply_pending_scratchpad_return(
            &mut state,
            &tab,
            "another-session",
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            generation,
        );
        assert!(state.pending_scratchpad_return.is_some());
        apply_pending_scratchpad_return(
            &mut state,
            &tab,
            &session,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            generation,
        );
        assert!(state.pending_scratchpad_return.is_none());
        assert_eq!(state.grid.selected_row_indices(), [2]);
    }

    #[test]
    fn scratchpad_return_selects_the_retained_null_row_by_its_primary_key() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            None,
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into()), (1, "event".into())],
            &[Some("3".into()), Some("invoice.created".into()), None],
        );
        let expected_row = state.grid.row_identity_at(2).unwrap().to_owned();
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        assert_eq!(state.grid.selected_row_indices(), [2]);
        assert_eq!(
            state.grid.table_state().cursor(),
            Some(expected_row.as_str())
        );
        assert_eq!(state.status, "Returned to captured row in retained page");
    }

    #[test]
    fn scratchpad_filter_keys_keep_existing_non_overlapping_filters() {
        let mut state = State::default();
        let overlapping = TableFilterInput {
            column: "id".into(),
            operator: TableFilterOperator::Equal,
            value: Some("99".into()),
            second_value: None,
        };
        let retained = TableFilterInput {
            column: "status".into(),
            operator: TableFilterOperator::Equal,
            value: Some("open".into()),
            second_value: None,
        };
        state.browse.filters = vec![overlapping.clone(), retained.clone()];
        state.install_scratchpad_filter_keys(vec![crate::scratchpad::ScratchpadPrimaryKeyValue {
            column: "id".into(),
            value: "3".into(),
        }]);
        assert_eq!(
            state.browse.filters,
            vec![
                TableFilterInput {
                    column: "id".into(),
                    operator: TableFilterOperator::Equal,
                    value: Some("3".into()),
                    second_value: None,
                },
                retained,
            ],
            "PK equalities lead and non-overlapping active filters are preserved"
        );
    }

    #[test]
    fn scratchpad_filter_keys_reset_offset_and_request_a_fresh_page() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        state.browse.offset = 12;
        state.install_scratchpad_filter_keys(vec![crate::scratchpad::ScratchpadPrimaryKeyValue {
            column: "id".into(),
            value: "3".into(),
        }]);
        assert_eq!(
            state.browse.offset, 0,
            "the filtered page must start from the first row"
        );
        assert_eq!(
            state.status, "Engine unavailable",
            "installing PK filters dispatches a page request (the fixture has no engine)"
        );
    }

    #[test]
    fn scratchpad_return_switches_to_inactive_database_tab_and_waits_for_its_page() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let source = tabs_host::active_tab_id(&state);
        tabs_host::add(&mut state);
        let target = tabs_host::active_tab_id(&state);
        state.profile = Some("fixture-profile".into());
        state.database = Some("fixture_database".into());
        state.table = Some("fixture_events".into());
        tabs_host::navigation_changed(&mut state);
        tabs_host::select(&mut state, &source, &mut Tx::default());
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            None,
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into()), (1, "event".into())],
            &[Some("3".into()), Some("invoice.created".into()), None],
        );
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        assert_eq!(tabs_host::active_tab_id(&state), target);
        assert_eq!(state.database.as_deref(), Some("fixture_database"));
        assert!(state.pending_scratchpad_return.is_some());
        assert!(!state.has_page);
    }

    #[test]
    fn mounted_sql_result_scratchpad_click_returns_to_the_retained_result_row() {
        use my_dbms_ffi::{ColumnChunk, ColumnKind, TableColumnRecord, TablePageRecord};
        use rune::{Env, Runtime};
        use rune_kit::Kit;

        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        state.profile = Some("fixture-profile".into());
        state.database = Some("fixture_database".into());
        state.table = Some("fixture_events".into());
        tabs_host::navigation_changed(&mut state);
        let identity_before = tabs_host::active_tab_id(&state);

        let page = TablePageRecord {
            columns: Some(vec![
                TableColumnRecord {
                    name: "id".into(),
                    data_type: "BIGINT".into(),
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
            ]),
            column_chunks: vec![
                ColumnChunk {
                    kind: ColumnKind::SignedInteger,
                    null_bitmap: Vec::new(),
                    int64_values: vec![1, 3],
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
                    string_values: vec!["invoice.sent".into(), "captured".into()],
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
            row_count: 2,
            column_count: 2,
            schema_generation: 1,
            effective_sort: None,
        };
        let prepared = grid::prepare_page("test-sql-result", &page, None).unwrap();
        state.query_grid.install_page(prepared);
        let target_identity = state.query_grid.row_identity_at(1).unwrap().to_owned();

        let entry = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "note",
            Some("captured"),
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("3".into()), Some("captured".into())],
        );
        let entry_key = format!("scratchpad-entry-{:?}", entry.id);
        state.scratchpad.add(entry);
        state.scratchpad_ui.selected_entry_id = None;

        let mut runtime = Runtime::new(
            state,
            |host, cx| {
                let mut overlays = Vec::new();
                crate::scratchpad_view::view(host, cx, &Kit::neutral(true), &mut overlays)
            },
            (900.0, 620.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        let item = runtime
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(entry_key.as_str()))
            .expect("SQL result scratchpad entry is mounted");
        let (x, y) = (item.rect[0] + 20.0, item.rect[1] + item.rect[3] / 2.0);
        runtime.pointer_down(x, y);
        runtime.frame(1.0 / 120.0);
        runtime.pointer_up(x, y);
        runtime.frame(1.0 / 120.0);

        let state = &runtime.state;
        assert_eq!(tabs_host::active_tab_id(state), identity_before);
        assert_eq!(state.profile.as_deref(), Some("fixture-profile"));
        assert_eq!(state.database.as_deref(), Some("fixture_database"));
        assert_eq!(state.table.as_deref(), Some("fixture_events"));
        assert_eq!(state.route, Route::Sql);
        assert_eq!(
            state.status,
            "Returned to captured SQL result row in retained results"
        );
        assert!(
            state.query_grid.table_state().is_selected(&target_identity),
            "the captured row must be selected in the retained result grid"
        );
        assert_eq!(
            state
                .query_inspector
                .as_ref()
                .map(|inspector| inspector.row_index),
            Some(1),
            "the captured row is inspected in the retained result"
        );
        assert!(state.pending_scratchpad_return.is_none());
    }

    #[test]
    fn sql_result_capture_reports_missing_row_without_running_sql() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        state.profile = Some("fixture-profile".into());
        state.database = Some("fixture_database".into());
        let entry = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "note",
            Some("captured"),
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("3".into()), Some("captured".into())],
        );
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        assert_eq!(
            state.status,
            "The captured SQL result row is no longer in the retained results. Rerun the query to bring it back."
        );
        assert!(state.query_inspector.is_none());
        assert!(state.pending_scratchpad_return.is_none());

        let no_key = ScratchpadEntry::capture_sql_result(
            "SQL result",
            "note",
            Some("captured"),
            "fixture-profile",
            "fixture_database",
            &[],
            &[],
        );
        ScratchpadHost::scratchpad_navigate(&mut state, no_key);
        assert_eq!(
            state.status,
            "This SQL result capture has no primary key; the exact row cannot be found again."
        );
    }

    #[test]
    fn failed_page_settles_only_the_matching_scratchpad_return_intent() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            None,
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("3".into())],
        );
        state.has_page = false;
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        let pending = state
            .pending_scratchpad_return
            .clone()
            .expect("navigate armed a return intent");
        assert_eq!(state.status, "Returning to captured row…");

        let generation = state.page_generation;
        state.page_generation = generation.wrapping_add(1);
        page_failed(
            &mut state,
            &pending.tab,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        assert!(
            state.pending_scratchpad_return.is_some(),
            "a later generation must not settle this intent"
        );

        state.page_generation = generation;
        page_failed(
            &mut state,
            &pending.tab,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
        );
        assert!(state.pending_scratchpad_return.is_none());
        assert_eq!(
            state.status,
            "Unavailable: the captured table page could not be loaded."
        );
    }

    #[test]
    fn superseding_table_navigation_cancels_pending_scratchpad_return() {
        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        state.has_page = false;
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            Some("captured".into()),
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("3".into())],
        );
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        assert!(state.pending_scratchpad_return.is_some());
        tabs_host::navigation_changed(&mut state);
        assert!(state.pending_scratchpad_return.is_none());
        state.has_page = true;
        let generation = state.page_generation;
        apply_pending_scratchpad_return(
            &mut state,
            "rune-tab-1",
            "rune-tab-session-1",
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            generation,
        );
        assert_eq!(state.status, "Returning to captured row…");
    }

    fn grid_scene() -> State {
        let mut state = State::default();
        super::super::fixture_grid_scene(&mut state);
        state
    }

    #[test]
    fn palette_navigation_actions_switch_and_exit_layers() {
        let mut state = State::default();
        show_palette(&mut state);
        assert!(state.palette_open);
        assert!(state.palette_ui.query.focused);

        CommandPaletteHost::palette_select(
            &mut state,
            Item::action(Action::BrowseTable),
            true,
            &mut Tx::default(),
        );
        assert!(matches!(state.palette_layer, Layer::Connections));
        CommandPaletteHost::palette_select(
            &mut state,
            Item::action(Action::RecentTables),
            true,
            &mut Tx::default(),
        );
        assert_eq!(state.palette_layer, Layer::RecentTables);
        assert!(CommandPaletteHost::palette_back(&mut state));
        assert_eq!(state.palette_layer, Layer::Default);
        assert!(!CommandPaletteHost::palette_back(&mut state));

        let mut state = grid_scene();
        show_palette(&mut state);
        state.palette_database_catalogs.remove("fixture-profile");
        CommandPaletteHost::palette_select(
            &mut state,
            Item::action(Action::ChangeDatabase),
            true,
            &mut Tx::default(),
        );
        assert!(
            state.palette_error.is_some(),
            "changing database loads the catalog for the active connection"
        );
        state.palette_error = None;
        CommandPaletteHost::palette_select(
            &mut state,
            Item::action(Action::ChangeTable),
            true,
            &mut Tx::default(),
        );
        assert!(matches!(state.palette_layer, Layer::Tables { .. }));

        state.palette_layer = Layer::BrowseTables {
            database: Database {
                profile_id: "fixture-profile".into(),
                name: "fixture_database".into(),
            },
        };
        assert!(CommandPaletteHost::palette_back(&mut state));
        assert!(matches!(state.palette_layer, Layer::BrowseDatabases { .. }));
    }

    #[test]
    fn palette_actions_report_missing_context_without_a_worker() {
        let mut state = State::default();
        state.palette_open = true;
        for (action, expected) in [
            (
                Action::ChangeDatabase,
                "Unavailable: select a connection before changing databases.",
            ),
            (
                Action::ChangeTable,
                "Unavailable: select a database before changing tables.",
            ),
            (Action::RefreshPage, "Unavailable: no table is open."),
            (Action::ReloadTables, "Unavailable: no database is open."),
            (
                Action::RefreshDatabaseCatalog,
                "Unavailable: no connection is selected.",
            ),
            (Action::AddFilter, "Unavailable: no table is open."),
            (Action::ClearFilters, "Unavailable: no table is open."),
        ] {
            state.status.clear();
            CommandPaletteHost::palette_select(
                &mut state,
                Item::action(action),
                true,
                &mut Tx::default(),
            );
            assert_eq!(state.status, expected, "action {action:?}");
        }
        CommandPaletteHost::palette_refresh(&mut state);
        assert_eq!(state.palette_layer, Layer::Default);
    }

    #[test]
    fn palette_catalog_loaders_dispatch_through_an_installed_worker_handle() {
        use my_dbms_ffi::ExplorerEngine;
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn sink_view(_: &State, _: &mut rune::Cx<State>) -> rune::El {
            rune::text("palette worker sink")
        }

        let dir = std::env::temp_dir().join(format!(
            "mydbms-rune-palette-worker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let engine = ExplorerEngine::open(dir.join("state.sqlite").to_string_lossy().into_owned())
            .expect("local application state opens");
        let sink = rune::App::new(rune::AppSpec::new(
            "palette worker sink",
            (100.0, 100.0),
            State::default,
            sink_view,
        ));
        let previous = ACTIVE_HANDLE.with(|h| h.lock().unwrap().clone());
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = Some(sink.handle()));

        let mut state = State::default();
        crate::tabs_host::initialize(&mut state, None);
        state.engine = Some(engine);
        state.profile = Some("missing-profile".into());
        state.database = Some("missing-database".into());
        state.palette_open = true;

        load_database_catalog(&mut state, "missing-profile".into(), true);
        assert!(state.palette_loading);

        let database = Database {
            profile_id: "missing-profile".into(),
            name: "missing-database".into(),
        };
        state.palette_layer = Layer::BrowseTables {
            database: database.clone(),
        };
        state.palette_loading = false;
        load_table_catalog(&mut state, database, true);
        assert!(state.palette_loading);

        state.palette_layer = Layer::Objects;
        state.palette_loading = false;
        load_object_catalog(&mut state, true);
        assert!(state.palette_loading);

        std::thread::sleep(std::time::Duration::from_millis(50));
        ACTIVE_HANDLE.with(|h| *h.lock().unwrap() = previous);
        drop(sink);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn palette_actions_and_refresh_dispatch_with_a_complete_context() {
        let mut state = State::default();
        crate::tabs_host::initialize(&mut state, None);
        state.palette_open = true;
        state.profile = Some("palette-profile".into());
        state.database = Some("palette_database".into());
        state.table = Some("palette_table".into());
        state.has_page = true;
        state.databases = vec!["palette_database".into()];

        for action in [
            Action::RefreshPage,
            Action::ReloadTables,
            Action::RefreshDatabaseCatalog,
            Action::OpenSettings,
            Action::DuplicateTab,
            Action::NewTab,
            Action::ExportTable,
            Action::ProfileColumnData,
            Action::OpenDiagnostics,
            Action::RefreshObjectCatalog,
        ] {
            state.palette_open = true;
            CommandPaletteHost::palette_select(
                &mut state,
                Item::action(action),
                true,
                &mut Tx::default(),
            );
        }

        let database = Database {
            profile_id: "palette-profile".into(),
            name: "palette_database".into(),
        };
        for layer in [
            Layer::BrowseDatabases {
                profile_id: "palette-profile".into(),
            },
            Layer::Databases,
            Layer::BrowseTables {
                database: database.clone(),
            },
            Layer::Tables {
                database: database.clone(),
            },
            Layer::Objects,
        ] {
            state.palette_open = true;
            state.palette_layer = layer.clone();
            CommandPaletteHost::palette_refresh(&mut state);
            CommandPaletteHost::palette_query_changed(&mut state);
        }
    }

    #[test]
    fn palette_destinations_navigate_databases_tables_and_tabs() {
        let mut state = grid_scene();
        show_palette(&mut state);
        let profile = state.profiles[0].clone();
        let connection = Item {
            id: "connection:fixture-profile".into(),
            title: profile.name.clone(),
            subtitle: None,
            destination: Destination::Connection(Profile {
                id: profile.id.clone(),
                name: profile.name.clone(),
                host: profile.host.clone(),
                port: profile.port,
                access_mode: "Read only".into(),
            }),
            recency_rank: None,
            frequency: None,
            search_text: None,
        };
        CommandPaletteHost::palette_select(&mut state, connection, true, &mut Tx::default());
        assert!(matches!(
            state.palette_layer,
            Layer::BrowseDatabases { ref profile_id } if profile_id == "fixture-profile"
        ));

        let database = Database {
            profile_id: "fixture-profile".into(),
            name: "fixture_database".into(),
        };
        CommandPaletteHost::palette_select(
            &mut state,
            Item::database(database.clone(), "database:"),
            true,
            &mut Tx::default(),
        );
        assert!(matches!(
            &state.palette_layer,
            Layer::BrowseTables { database: current } if current == &database
        ));
        assert!(CommandPaletteHost::palette_back(&mut state));

        state.palette_layer = Layer::Databases;
        CommandPaletteHost::palette_select(
            &mut state,
            Item::database(
                Database {
                    profile_id: "another-profile".into(),
                    name: "tenant".into(),
                },
                "database:",
            ),
            true,
            &mut Tx::default(),
        );
        assert_eq!(
            state.status,
            "Unavailable: this database belongs to a different active connection."
        );
        CommandPaletteHost::palette_select(
            &mut state,
            Item::database(database.clone(), "database:"),
            true,
            &mut Tx::default(),
        );
        assert_eq!(state.database.as_deref(), Some("fixture_database"));

        state.palette_layer = Layer::Tables {
            database: database.clone(),
        };
        CommandPaletteHost::palette_select(
            &mut state,
            Item::table(
                Table {
                    database: database.clone(),
                    name: "fixture_events".into(),
                },
                "table:",
                None,
            ),
            true,
            &mut Tx::default(),
        );
        assert_eq!(state.table.as_deref(), Some("fixture_events"));

        CommandPaletteHost::palette_select(
            &mut state,
            Item::table(
                Table {
                    database: Database {
                        profile_id: "missing-profile".into(),
                        name: "tenant".into(),
                    },
                    name: "events".into(),
                },
                "table:",
                None,
            ),
            true,
            &mut Tx::default(),
        );
        assert_eq!(
            state.status,
            "Unavailable: this connection profile no longer exists."
        );

        let tab_id = tabs_host::active_tab_id(&state);
        CommandPaletteHost::palette_select(
            &mut state,
            Item {
                id: format!("tab:{tab_id}"),
                title: "Fixture".into(),
                subtitle: None,
                destination: Destination::Tab {
                    context_id: tab_id.clone(),
                    title: "Fixture".into(),
                },
                recency_rank: None,
                frequency: None,
                search_text: None,
            },
            false,
            &mut Tx::default(),
        );
        assert_eq!(tabs_host::active_tab_id(&state), tab_id);
        assert!(!state.palette_open);
    }

    #[test]
    fn catalog_loaders_report_unavailable_workers_and_reuse_cached_catalogs() {
        let mut state = grid_scene();
        state.palette_open = true;
        let profile_id = "fixture-profile".to_owned();
        let database = Database {
            profile_id: profile_id.clone(),
            name: "fixture_database".into(),
        };

        state.palette_loading = true;
        load_database_catalog(&mut state, profile_id.clone(), false);
        assert!(state.palette_error.is_none());
        state.palette_loading = false;
        load_database_catalog(&mut state, profile_id.clone(), false);
        assert_eq!(
            state.palette_error.as_deref(),
            Some("Database catalog unavailable: engine is not ready.")
        );
        load_table_catalog(&mut state, database.clone(), false);
        assert_eq!(
            state.palette_error.as_deref(),
            Some("Table catalog unavailable: engine is not ready.")
        );
        load_object_catalog(&mut state, false);
        assert_eq!(
            state.palette_error.as_deref(),
            Some("Object catalog unavailable: engine is not ready.")
        );

        let mut state = State::default();
        state.palette_open = true;
        load_object_catalog(&mut state, false);
        assert_eq!(
            state.palette_error.as_deref(),
            Some("Object catalog needs a connection and database.")
        );

        let mut state = grid_scene();
        state.palette_open = true;
        state
            .palette_database_catalogs
            .insert(profile_id.clone(), vec!["fixture_database".into()]);
        state.palette_table_catalogs.insert(
            (profile_id.clone(), "fixture_database".into()),
            vec!["fixture_events".into()],
        );
        load_database_catalog(&mut state, profile_id.clone(), false);
        load_table_catalog(&mut state, database.clone(), false);
        assert!(state.palette_error.is_none());

        schema_diagnostics::object_catalog::store(
            &profile_id,
            "fixture_database",
            ObjectCatalog::default(),
        );
        load_object_catalog(&mut state, false);
        assert!(state.palette_error.is_none());
        schema_diagnostics::object_catalog::invalidate();
    }

    #[test]
    fn object_source_viewer_settles_missing_engine_and_stale_results() {
        let mut state = grid_scene();
        open_object_source(
            &mut state,
            "TRIGGER".into(),
            "tenant".into(),
            "trg".into(),
            "`tenant`.`trg`".into(),
        );
        assert_eq!(state.route, Route::Overview);
        assert_eq!(state.overview.object_source.kind, "TRIGGER");
        assert!(state.overview.object_source.error.is_none());

        state.profile = None;
        open_object_source(
            &mut state,
            "VIEW".into(),
            "tenant".into(),
            "v".into(),
            "`tenant`.`v`".into(),
        );
        assert_eq!(
            state.status,
            "Unavailable: select a connection and database first."
        );

        let mut state = grid_scene();
        state.engine = None;
        open_object_source(
            &mut state,
            "VIEW".into(),
            "tenant".into(),
            "v".into(),
            "`tenant`.`v`".into(),
        );
        assert_eq!(
            state.overview.object_source.error.as_deref(),
            Some("Definition unavailable — the engine is not ready.")
        );

        let mut state = grid_scene();
        state.engine = Some(
            ExplorerEngine::open(
                std::env::temp_dir()
                    .join(format!("rune-object-source-{}.sqlite", std::process::id()))
                    .to_string_lossy()
                    .into_owned(),
            )
            .expect("isolated test engine"),
        );
        let previous = ACTIVE_HANDLE.with(|h| h.lock().expect("handle lock").clone());
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = None);
        open_object_source(
            &mut state,
            "VIEW".into(),
            "tenant".into(),
            "v".into(),
            "`tenant`.`v`".into(),
        );
        assert_eq!(
            state.overview.object_source.error.as_deref(),
            Some("Definition unavailable — app handle is missing.")
        );
        ACTIVE_HANDLE.with(|h| *h.lock().expect("handle lock") = previous);

        let identity = ("fixture-profile".to_owned(), "fixture_database".to_owned());
        let generation = state.overview.object_source.generation;
        complete_object_source(
            &mut state,
            identity.clone(),
            generation,
            Ok("SELECT 1".into()),
        );
        assert_eq!(
            state.overview.object_source.source.as_deref(),
            Some("SELECT 1")
        );
        complete_object_source(
            &mut state,
            identity.clone(),
            generation,
            Err(my_dbms_ffi::ExplorerError::InvalidQuery),
        );
        assert!(state
            .overview
            .object_source
            .error
            .as_deref()
            .unwrap()
            .starts_with("Definition could not be read:"));
        let stale = state.overview.object_source.source.clone();
        complete_object_source(
            &mut state,
            ("other".into(), "other".into()),
            generation,
            Ok("x".into()),
        );
        assert_eq!(state.overview.object_source.source, stale);
    }

    #[test]
    fn capture_and_pending_return_guards_report_missing_or_truncated_sources() {
        let mut state = State::default();
        capture_cell(&mut state, 0, 0);
        assert_eq!(
            state.status,
            "Unavailable: raw cell source is no longer present."
        );

        let mut state = grid_scene();
        capture_cell(&mut state, 99, 0);
        assert_eq!(
            state.status,
            "Unavailable: raw cell source is no longer present."
        );
        capture_cell(&mut state, 2, 4);
        assert_eq!(
            state.status,
            "Unavailable: this cell is only a truncated preview."
        );
        capture_cell(&mut state, 0, 0);
        assert_eq!(state.status, "Cell added to scratchpad");
        assert_eq!(state.scratchpad.entries().len(), 1);

        step_table_history(&mut state, true);
        crate::diagnostics_dispatch::refresh_plan_lab_context(&mut state);
        assert!(state.diagnostics.plan_lab.context.is_none());

        let mut state = State::default();
        super::super::fixture_null_scratchpad_scene(&mut state);
        tabs_host::initialize(&mut state, None);
        let entry = ScratchpadEntry::capture(
            "fixture_events",
            "note",
            None,
            "fixture-profile",
            "fixture_database",
            &[(0, "id".into())],
            &[Some("3".into())],
        );
        state.has_page = false;
        ScratchpadHost::scratchpad_navigate(&mut state, entry);
        let tab = tabs_host::active_tab_id(&state);
        let session = tabs_host::active_session_id(&state);
        let generation = state.page_generation;
        apply_pending_scratchpad_return(
            &mut state,
            &tab,
            &session,
            "fixture-profile",
            "fixture_database",
            "fixture_events",
            generation,
        );
        assert!(state.pending_scratchpad_return.is_some());
        assert_eq!(state.status, "Returning to captured row…");
    }
}
