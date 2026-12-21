//! Chained UI flows covering tab retention, settings persistence, modal Escape
//! layering, filter validation, and query failure/retry. Each flow drives the
//! mounted Rune tree through Runtime pointer/key events and checks both state
//! invariants and the keys/roles that are actually on screen.

use super::e2e_harness::{page, Harness};
use super::*;
use my_dbms_ffi::ExplorerError;
use query::query_view::QueryConsoleHost;
use rune::{Env, Key, KeyEvent, Runtime};

fn engine_path(label: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "mydbms-e2e-c-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("isolated engine directory");
    dir.join("state.sqlite").to_string_lossy().into_owned()
}

fn open_engine(path: &str) -> Arc<ExplorerEngine> {
    ExplorerEngine::open(path.to_owned()).expect("synthetic test engine opens")
}

fn synthetic_engine(label: &str) -> Arc<ExplorerEngine> {
    open_engine(&engine_path(label))
}

fn active_key(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| element.key.as_deref() == Some(key) && !element.exiting)
}

fn any_key(rt: &Runtime<State>, key: &str) -> bool {
    rt.elements()
        .iter()
        .any(|element| element.key.as_deref() == Some(key))
}

fn mounted_text_contains(rt: &Runtime<State>, fragment: &str) -> bool {
    rt.elements().iter().any(|element| {
        element
            .text
            .as_deref()
            .is_some_and(|text| text.contains(fragment))
    })
}

fn click_key(rt: &mut Runtime<State>, key: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected mounted control {key}"))
        .rect;
    let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn click_radio_labeled_in(rt: &mut Runtime<State>, label: &str, path_fragment: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .find(|element| {
            element.role == "radio"
                && element.label.as_deref() == Some(label)
                && element.path.contains(path_fragment)
        })
        .unwrap_or_else(|| panic!("expected {label} radio in {path_fragment}"))
        .rect;
    let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn type_text(rt: &mut Runtime<State>, text: &str) {
    for (index, ch) in text.chars().enumerate() {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Default::default(),
        });
        rt.frame((index + 1) as f64 / 60.0);
    }
}

fn chord(rt: &mut Runtime<State>, key: char) {
    rt.key(KeyEvent {
        key: Key::Command(key),
        mods: rune::Mods {
            cmd: true,
            ..Default::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

fn press_escape(rt: &mut Runtime<State>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn press_enter(rt: &mut Runtime<State>) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Default::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn click_first_cell(rt: &mut Runtime<State>, column_identity: &str) {
    rt.frame(0.0);
    let rect = rt
        .elements()
        .into_iter()
        .filter(|element| element.role == "gridcell" && element.path.contains(column_identity))
        .min_by(|left, right| left.rect[1].total_cmp(&right.rect[1]))
        .unwrap_or_else(|| panic!("no mounted gridcell for {column_identity}"))
        .rect;
    let point = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_move(point.0, point.1);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(point.0, point.1);
    rt.pointer_up(point.0, point.1);
    rt.frame(1.0 / 60.0);
}

fn settle_until(rt: &mut Runtime<State>, what: &str, predicate: impl Fn(&Runtime<State>) -> bool) {
    const MAX_FRAMES: usize = 360;
    for _frame in 0..MAX_FRAMES {
        rt.frame(1.0 / 60.0);
        if predicate(rt) {
            return;
        }
    }
    let keys: Vec<String> = rt
        .elements()
        .iter()
        .filter_map(|element| element.key.clone())
        .collect();
    panic!("timed out after {MAX_FRAMES} frames waiting for {what}; mounted keys: {keys:?}");
}

fn result_page(value: &str) -> TablePageRecord {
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

fn install_result(state: &mut State, tab_id: &str, value: &str) {
    let page = result_page(value);
    let prepared = grid::prepare_page(format!("query:e2e-c:{tab_id}"), &page, None)
        .expect("bounded synthetic result page");
    state.query_prepared = Some(prepared);
    state.install_query_page(page);
    state.query_model.last_run_sql = "SELECT 42;".into();
    state.query_model.result_rows = 1;
    state.query_model.message = "Accepted result".into();
}

#[test]
fn e2e_new_tab_query_switch_back_retains_editor() {
    let mut state = State::default();
    tabs_host::initialize(&mut state, None);
    state.route = Route::Sql;
    let original_id = state.tabs.as_ref().unwrap().active().id.clone();

    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.on_key = Some(copy_shortcut);
    runtime.frame(0.0);
    assert!(active_key(&runtime, "add-context-tab"));
    assert!(active_key(&runtime, "context-tab-strip"));

    click_key(&mut runtime, "add-context-tab");
    let new_id = runtime.state.tabs.as_ref().unwrap().active().id.clone();
    assert_ne!(new_id, original_id, "a new context tab became active");
    click_key(&mut runtime, "route-sql");
    assert_eq!(runtime.state.route, Route::Sql);
    assert!(active_key(&runtime, "sql-editor"));

    click_key(&mut runtime, "sql-editor");
    type_text(&mut runtime, "SELECT 42;");
    assert_eq!(runtime.state.query_model.editor.text, "SELECT 42;");
    install_result(&mut runtime.state, &new_id, "42");
    runtime.invalidate();
    runtime.frame(1.0 / 60.0);
    assert_eq!(runtime.state.query_grid.row_count(), 1);
    assert!(active_key(&runtime, "sql-results"));
    assert!(mounted_text_contains(&runtime, "1 row"));
    assert!(active_key(&runtime, "sql-editor"));

    click_key(&mut runtime, &format!("context-tab-{original_id}"));
    assert_eq!(
        runtime.state.tabs.as_ref().unwrap().active().id,
        original_id
    );
    assert_ne!(runtime.state.query_model.editor.text, "SELECT 42;");
    assert!(active_key(&runtime, "sql-editor"));

    click_key(&mut runtime, &format!("context-tab-{new_id}"));
    assert_eq!(runtime.state.tabs.as_ref().unwrap().active().id, new_id);
    assert_eq!(runtime.state.query_model.editor.text, "SELECT 42;");
    assert_eq!(runtime.state.query_grid.row_count(), 1);
    assert_eq!(runtime.state.query_model.result_rows, 1);
    assert_eq!(runtime.state.query_model.message, "Accepted result");
    assert!(active_key(&runtime, "sql-editor"));
    assert!(active_key(&runtime, "sql-results"));
    assert!(mounted_text_contains(&runtime, "1 row"));

    assert!(active_key(&runtime, &format!("context-tab-close-{new_id}")));
    click_key(&mut runtime, &format!("context-tab-close-{new_id}"));
    if runtime.state.pending_tab_close.is_some() {
        click_key(&mut runtime, "tab-close-confirm");
    }
    assert!(!runtime.state.query_tab_runtime.contains_key(&new_id));
    assert_ne!(runtime.state.tabs.as_ref().unwrap().active().id, new_id);
    assert!(active_key(&runtime, "context-tab-strip"));
    assert!(active_key(&runtime, "sql-editor"));
    assert_ne!(runtime.state.query_model.editor.text, "SELECT 42;");
    assert_eq!(runtime.state.query_grid.row_count(), 0);
    settle_until(
        &mut runtime,
        "the closed tab's stale status to clear",
        |rt| !mounted_text_contains(rt, "Accepted result"),
    );
}

#[test]
fn e2e_settings_change_persists_across_fake_relaunch() {
    let state_path = engine_path("settings-relaunch");
    let engine = open_engine(&state_path);
    let sink = App::new(AppSpec::new(
        "settings e2e sink",
        (100.0, 100.0),
        State::default,
        view,
    ));
    let previous = ACTIVE_HANDLE.with(|handle| handle.lock().unwrap().clone());
    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = Some(sink.handle()));

    let mut state = State::default();
    state.engine = Some(Arc::clone(&engine));
    state.settings_loaded = true;
    state.settings.poll_autosave(0.0);
    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.poll = Some(shell_poll);
    runtime.frame(0.0);

    click_key(&mut runtime, "route-settings");
    assert_eq!(runtime.state.route, Route::Settings);
    assert!(active_key(&runtime, "settings-panel"));

    click_radio_labeled_in(&mut runtime, "Start fresh", "startup-mode-segmented");
    assert_eq!(
        runtime.state.settings.settings.startup_mode,
        settings::StartupMode::Fresh
    );
    assert!(active_key(&runtime, "settings-panel"));
    assert!(active_key(&runtime, "startup-mode-segmented"));

    runtime.frame(0.1);
    assert!(runtime.wake_deadline().is_some(), "autosave arms a wake");
    settle_until(&mut runtime, "settings autosave dispatch", |rt| {
        rt.state.settings.saving
    });
    settings_save_host::flush_settings_save();

    let saved = {
        let store = engine::FfiSettingsStore::new(Arc::clone(&engine));
        settings::load_settings(&store).expect("settings persisted through the save worker")
    };
    assert_eq!(saved.startup_mode, settings::StartupMode::Fresh);

    drop(engine);
    let session = startup_session::decode_saved_session(Some(
        r#"{"tabs":[{"profileID":"fixture-profile","databaseName":"fixture_database"}],"activeTabIndex":0}"#,
    ))
    .expect("synthetic saved session decodes");
    let reopened = open_engine(&state_path);
    let mut relaunched = State::default();
    relaunched.engine = Some(reopened);
    relaunched.saved_session = Some(session);
    let store = engine::FfiSettingsStore::new(Arc::clone(relaunched.engine.as_ref().unwrap()));
    relaunched.settings.settings =
        settings::load_settings(&store).expect("settings after relaunch");
    assert_eq!(
        relaunched.settings.settings.startup_mode,
        settings::StartupMode::Fresh
    );
    assert_eq!(relaunched.saved_session.as_ref().unwrap().tabs.len(), 1);

    let mut relaunched_runtime =
        Runtime::new(relaunched, view, (1280.0, 800.0), Env::new(true, 1.0));
    relaunched_runtime.frame(0.0);
    click_key(&mut relaunched_runtime, "route-settings");
    assert_eq!(relaunched_runtime.state.route, Route::Settings);
    assert!(active_key(&relaunched_runtime, "settings-panel"));
    assert_eq!(
        relaunched_runtime.state.settings.settings.startup_mode,
        settings::StartupMode::Fresh
    );

    ACTIVE_HANDLE.with(|handle| *handle.lock().unwrap() = previous);
    drop(sink);
}

#[test]
fn e2e_modal_escape_layers_and_chord_blocking() {
    let mut state = State::default();
    tabs_host::initialize(&mut state, None);
    fixture_grid_scene(&mut state);
    let tabs_before = state.tabs.as_ref().unwrap().tabs().len();
    let generation_before = state.page_generation;

    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.on_key = Some(copy_shortcut);
    runtime.frame(0.0);
    assert!(active_key(&runtime, "browse-grid"));

    chord(&mut runtime, 'k');
    assert!(runtime.state.palette_open);
    assert!(active_key(&runtime, "command-palette-overlay"));

    chord(&mut runtime, 't');
    chord(&mut runtime, 'r');
    assert_eq!(
        runtime.state.tabs.as_ref().unwrap().tabs().len(),
        tabs_before,
        "Cmd+T must not fire behind the palette"
    );
    assert_eq!(
        runtime.state.page_generation, generation_before,
        "Cmd+R must not refetch behind the palette"
    );
    assert!(runtime.state.palette_open);

    press_escape(&mut runtime);
    assert!(!runtime.state.palette_open);
    settle_until(&mut runtime, "the palette overlay to dismiss", |rt| {
        !any_key(rt, "command-palette-overlay")
    });
    assert!(active_key(&runtime, "browse-grid"));

    cell_host::open(&mut runtime.state, 1, 1);
    runtime.invalidate();
    runtime.frame(1.0 / 60.0);
    assert!(runtime.state.cell_editor.is_some());
    assert!(any_key(&runtime, "cell-editor-modal-content"));
    assert!(active_key(&runtime, "browse-grid"));

    let tabs_before_cell = runtime.state.tabs.as_ref().unwrap().tabs().len();
    chord(&mut runtime, 'k');
    chord(&mut runtime, 't');
    chord(&mut runtime, 'r');
    assert!(
        !runtime.state.palette_open,
        "Cmd+K is blocked by the cell editor"
    );
    assert_eq!(
        runtime.state.tabs.as_ref().unwrap().tabs().len(),
        tabs_before_cell
    );
    assert_eq!(runtime.state.page_generation, generation_before);
    assert!(any_key(&runtime, "cell-editor-modal-content"));

    press_escape(&mut runtime);
    assert!(runtime.state.cell_editor.is_none());
    settle_until(&mut runtime, "the cell editor modal to dismiss", |rt| {
        !any_key(rt, "cell-editor-modal-content")
    });
    assert!(active_key(&runtime, "browse-grid"));

    chord(&mut runtime, 'k');
    assert!(
        runtime.state.palette_open,
        "global chords work again after Escape"
    );
    assert!(active_key(&runtime, "command-palette-overlay"));
    press_escape(&mut runtime);
    assert!(!runtime.state.palette_open);
}

#[test]
fn e2e_filter_validation_error_and_retry() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.engine = Some(synthetic_engine("filter-validation"));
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
    let generation_before = state.page_generation;

    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.on_key = Some(copy_shortcut);
    runtime.frame(0.0);
    assert!(active_key(&runtime, "filter-value"));
    assert!(active_key(&runtime, "filter-editor-apply"));
    assert!(active_key(&runtime, "browse-grid"));

    click_key(&mut runtime, "filter-editor-apply");
    assert_eq!(
        runtime.state.filter_editor.validation,
        Some(filter_editor::FilterValidationError::MissingValue)
    );
    assert!(
        runtime.state.browse.filters.is_empty(),
        "an invalid draft applies no filter"
    );
    assert!(runtime.state.filter_editor.applied.is_empty());
    assert!(mounted_text_contains(&runtime, "Enter a filter value."));
    assert!(active_key(&runtime, "browse-grid"));

    chord(&mut runtime, 'k');
    assert!(runtime.state.palette_open);
    let generation_with_modal = runtime.state.page_generation;
    chord(&mut runtime, 'r');
    assert_eq!(
        runtime.state.page_generation, generation_with_modal,
        "Cmd+R while a modal owns the keyboard is ignored"
    );
    assert!(runtime.state.browse.filters.is_empty());
    assert!(active_key(&runtime, "command-palette-overlay"));
    press_escape(&mut runtime);
    assert!(!runtime.state.palette_open);

    click_key(&mut runtime, "filter-value");
    type_text(&mut runtime, "invoice.created");
    assert_eq!(
        runtime.state.filter_editor.rows[0].displayed_value(),
        "invoice.created"
    );

    chord(&mut runtime, 'r');
    assert!(
        runtime.state.page_generation > generation_before,
        "a valid retry requests a fresh page"
    );
    assert_eq!(runtime.state.browse.filters.len(), 1);
    assert_eq!(
        runtime.state.browse.filters[0].value.as_deref(),
        Some("invoice.created")
    );
    assert_eq!(
        runtime.state.filter_editor.applied,
        runtime.state.browse.filters
    );
    assert!(runtime.state.filter_editor.validation.is_none());
    assert_eq!(runtime.state.status, filter_host::FILTER_APPLIED_STATUS);
    assert!(
        active_key(&runtime, "filter-editor-apply"),
        "a successful apply keeps the editor mounted"
    );
    assert!(!active_key(&runtime, "filter-add"));
    assert!(active_key(&runtime, "browse-grid"));
    assert!(
        runtime.state.grid.row_count() > 0,
        "retained rows stay mounted"
    );
}

#[test]
fn e2e_query_error_then_retry_success() {
    let mut state = State::default();
    fixture_sql_scene(&mut state);
    state.engine = Some(synthetic_engine("query-error-retry"));
    let context = query::QueryContext {
        profile_id: state
            .profile
            .clone()
            .unwrap_or_else(|| "fixture-profile".into()),
        database: state
            .database
            .clone()
            .unwrap_or_else(|| "fixture_database".into()),
        access_mode: ProfileAccessMode::ReadOnly,
    };
    let malformed = "SELEC * FROM fixture_events;";
    let request = match state.query_model.controller.prepare(
        &context,
        malformed,
        0,
        query::StatementSelection::All,
        25,
    ) {
        query::PrepareQuery::Dispatch(request) => request,
        other => panic!("malformed SQL still prepares a bounded request: {other:?}"),
    };
    state.query_context_key = Some((context.profile_id.clone(), context.database.clone()));
    state.query_model.editor = TextEdit::new(malformed);

    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.on_key = Some(copy_shortcut);
    runtime.frame(0.0);
    assert!(active_key(&runtime, "sql-editor"));
    assert!(active_key(&runtime, "query-console"));
    assert_eq!(runtime.state.query_grid.row_count(), 1, "stale fixture row");

    query_completed_guarded(
        &mut runtime.state,
        request.generation,
        Err(ExplorerError::InvalidQuery),
    );
    runtime.invalidate();
    settle_until(&mut runtime, "the query error banner", |rt| {
        active_key(rt, "query-status-copy") && mounted_text_contains(rt, "read-only")
    });
    assert!(matches!(
        runtime.state.query_model.controller.state(),
        query::QueryConsoleState::Failed { .. }
    ));
    assert!(runtime.state.query_model.error.is_some());
    assert_eq!(runtime.state.query_grid.row_count(), 0, "no stale rows");
    assert_eq!(runtime.state.query_model.result_rows, 0);
    assert!(runtime.state.query_model.last_run_sql.is_empty());
    assert!(runtime.state.query_model.active_token.is_none());
    assert!(active_key(&runtime, "sql-editor"));

    click_key(&mut runtime, "sql-editor");
    chord(&mut runtime, 'a');
    type_text(&mut runtime, "SELECT 1;");
    assert_eq!(runtime.state.query_model.editor.text, "SELECT 1;");

    let retry_sql = "SELECT 1;";
    let retry = match runtime.state.query_model.controller.prepare(
        &context,
        retry_sql,
        0,
        query::StatementSelection::All,
        25,
    ) {
        query::PrepareQuery::Dispatch(request) => request,
        other => panic!("a valid statement prepares a request: {other:?}"),
    };
    {
        let model = &mut runtime.state.query_model;
        model.error = None;
        model.message = "Running query…".into();
        model.active_token = Some(retry.token.clone());
        model.last_run_sql = retry.sent_sql();
        model.last_run_context = Some((context.profile_id.clone(), context.database.clone()));
        model.run_started_at = Some(browse_refresh_host::monotonic_now());
    }
    let page = result_page("1");
    let prepared = grid::prepare_page(
        format!("query:e2e-c:retry:{}", retry.generation),
        &page,
        None,
    )
    .expect("bounded retry result page");
    runtime.state.query_prepared = Some(prepared);
    query_completed_guarded(
        &mut runtime.state,
        retry.generation,
        Ok(query::QueryRunResult {
            page,
            statements_completed: 1,
            continuation_guard: None,
            rerun_notice: None,
        }),
    );
    runtime.invalidate();
    settle_until(&mut runtime, "the successful result row", |rt| {
        active_key(rt, "sql-results")
            && mounted_text_contains(rt, "1 row")
            && rt.state.query_grid.row_count() == 1
    });
    assert!(matches!(
        runtime.state.query_model.controller.state(),
        query::QueryConsoleState::Succeeded { .. }
    ));
    assert!(runtime.state.query_model.error.is_none());
    assert_eq!(runtime.state.query_model.result_rows, 1);
    assert!(active_key(&runtime, "sql-editor"));
    assert!(active_key(&runtime, "query-status-copy"));
    assert!(active_key(&runtime, "sql-results"));
    assert!(mounted_text_contains(&runtime, "1 row"));
}

#[test]
fn e2e_row_delete_menu_preview_copy_confirm_patches_page_locally() {
    let mut h = Harness::fixture();
    h.rt.state.profiles[0].access_mode = ProfileAccessMode::ReadWrite;
    h.invalidate();
    h.frame(0.0);
    let previous_handle = h.activate_handle();
    let clipboard = h.use_memory_clipboard();

    let rows_before = h.rt.state.grid.row_count();
    assert_eq!(rows_before, 12);
    let column =
        h.rt.state
            .grid
            .column_identity_at(1)
            .expect("event column identity")
            .to_owned();
    let cell = h.cell_rect(&column);
    let point = (cell[0] + 20.0, cell[1] + cell[3] / 2.0);
    h.rt.pointer_move(point.0, point.1);
    h.frame(1.0 / 60.0);
    h.rt.secondary_down(point.0, point.1);
    h.rt.secondary_up(point.0, point.1);
    h.frame(1.0 / 60.0);
    h.assert_mounted("grid-cell-menu-menu", "menu");

    h.click_label("Delete Row", "menuitem");
    assert!(h.rt.state.row_delete_preview.is_some());
    assert!(h.rt.state.row_delete_confirmation.is_none());
    assert_eq!(h.rt.state.status, "Preparing delete SQL…");
    assert!(
        !h.has("row-delete-modal-content"),
        "no SQL sheet is shown before the preview arrives"
    );
    assert_eq!(
        h.rt.state.grid.row_count(),
        rows_before,
        "requesting the preview deletes nothing"
    );

    let input =
        h.rt.state
            .row_delete_preview
            .as_ref()
            .expect("preview pending")
            .input
            .clone();
    let key_value = input.rows[0].primary_key_values[0].value.clone();
    let sql = format!("DELETE FROM `fixture_database`.`fixture_events` WHERE `id` = {key_value}");
    h.complete_row_delete_preview(Ok(vec![sql.clone()]));
    assert!(h.rt.state.row_delete_preview.is_none());
    let confirmation =
        h.rt.state
            .row_delete_confirmation
            .as_ref()
            .expect("preview completion shows the confirmation");
    assert_eq!(confirmation.sql, vec![sql.clone()]);
    assert_eq!(confirmation.row_count, 1);
    assert_eq!(
        h.rt.state.status,
        "Review the SQL, then confirm the delete."
    );
    assert!(h.has("row-delete-modal-content"));
    assert_eq!(h.find("row-delete-sql").text.as_deref(), Some(sql.as_str()));
    h.assert_mounted("row-delete-copy-sql", "button");
    h.assert_mounted("row-delete-confirm", "button");
    assert_eq!(
        h.rt.state.grid.row_count(),
        rows_before,
        "the preview never deletes"
    );

    let identity = confirmation.context.row_identities[0].clone();
    h.click_key("row-delete-copy-sql");
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some(sql.as_str()),
        "Copy SQL must put the exact previewed statements on the clipboard"
    );

    let generation = h.rt.state.page_generation;
    h.click_key("row-delete-confirm");
    assert!(h.rt.state.row_delete_confirmation.is_none());
    assert!(h.rt.state.row_delete_pending_delete.is_some());
    assert_eq!(h.rt.state.status, "Deleting rows…");
    assert_eq!(
        h.rt.state.grid.row_count(),
        rows_before,
        "confirm only dispatches the worker"
    );

    h.complete_row_delete(Ok(1));
    assert_eq!(h.rt.state.grid.row_count(), rows_before - 1);
    assert!(
        (0..h.rt.state.grid.row_count())
            .all(|row| h.rt.state.grid.row_identity_at(row) != Some(identity.as_str())),
        "the deleted row leaves the retained page"
    );
    assert_eq!(h.rt.state.status, "Deleted 1 row.");
    assert_eq!(
        h.rt.state.page_generation,
        generation + 1,
        "the local patch fences stale completions"
    );
    assert!(
        !h.rt.state.loading,
        "a full local patch must not refetch the page"
    );
    assert!(h.rt.state.pending_refresh_status.is_none());
    assert!(h.rt.state.error.is_none());
    assert!(h.rt.state.row_delete_pending_delete.is_none());
    assert!(h.has("browse-grid"));

    h.restore_handle(previous_handle);
}

#[test]
fn e2e_command_palette_toggle_inspector_and_add_filter() {
    let mut state = State::default();
    fixture_grid_scene(&mut state);
    state.filter_editor_expanded = false;
    let generation = state.page_generation;
    let mut runtime = Runtime::new(state, view, (1280.0, 800.0), Env::new(true, 1.0));
    runtime.on_key = Some(copy_shortcut);
    runtime.frame(0.0);
    assert!(active_key(&runtime, "browse-grid"));
    assert!(active_key(&runtime, "filter-add"));

    let column = runtime
        .state
        .grid
        .column_identity_at(1)
        .expect("event column identity")
        .to_owned();
    click_first_cell(&mut runtime, &column);
    assert_eq!(runtime.state.grid.selected_row_indices(), vec![0]);
    assert_eq!(
        runtime
            .state
            .inspector
            .as_ref()
            .expect("a cell click inspects the row")
            .row_index,
        0
    );

    press_escape(&mut runtime);
    assert!(runtime.state.inspector.is_none());
    assert_eq!(
        runtime.state.grid.selected_row_indices(),
        vec![0],
        "closing the inspector keeps the grid selection"
    );

    chord(&mut runtime, 'k');
    assert!(runtime.state.palette_open);
    assert!(active_key(&runtime, "command-palette-overlay"));
    type_text(&mut runtime, "toggle inspector");
    assert_eq!(
        runtime.state.palette_results.items[0].title,
        "Toggle inspector"
    );
    press_enter(&mut runtime);
    assert!(!runtime.state.palette_open, "the palette closes on select");
    settle_until(&mut runtime, "the palette overlay to dismiss", |rt| {
        !any_key(rt, "command-palette-overlay")
    });
    assert_eq!(
        runtime
            .state
            .inspector
            .as_ref()
            .expect("Toggle inspector opens the panel")
            .row_index,
        0
    );
    assert!(active_key(&runtime, "row-inspector"));

    chord(&mut runtime, 'k');
    assert!(runtime.state.palette_open);
    type_text(&mut runtime, "add filter");
    assert_eq!(runtime.state.palette_results.items[0].title, "Add filter");
    press_enter(&mut runtime);
    assert!(!runtime.state.palette_open);
    settle_until(
        &mut runtime,
        "the second palette overlay to dismiss",
        |rt| !any_key(rt, "command-palette-overlay"),
    );
    assert!(runtime.state.filter_editor_expanded);
    let id = runtime.state.filter_editor.rows[0].id;
    assert!(runtime.state.filter_editor.rows[0].value_edit.focused);
    assert!(
        runtime.elements().iter().any(|element| {
            element.focused
                && element.role == "textbox"
                && element.path.contains(&format!("filter-value-{id}"))
        }),
        "Add filter focuses the selected row's value field"
    );
    assert_eq!(
        runtime.state.page_generation, generation,
        "palette actions must not refetch the page"
    );
}

#[test]
fn e2e_browse_tab_retention_across_two_tables() {
    let mut h = Harness::empty();
    let previous_handle = h.activate_handle();
    h.click_key("connection-profile-fixture-profile-01");
    let catalog_generation = h.rt.state.database_catalog_generation;
    complete_database_catalog_load(
        &mut h.rt.state,
        "fixture-profile-01",
        catalog_generation,
        Ok(vec!["fixture_database".into()]),
        Vec::new(),
    );
    h.invalidate();
    h.frame(0.0);
    h.settle(4);
    h.click_key("database-row-0");
    h.install_table_catalog(&["orders", "events"]);
    h.frame(0.0);
    h.settle(2);

    // Orders: a filtered, sorted second page with one selected, inspected row.
    h.click_key("orders");
    assert_eq!(h.rt.state.table.as_deref(), Some("orders"));
    h.complete_page(page(
        &["invoice.created", "payment.authorized"],
        0,
        25,
        true,
    ));

    h.click_key("filter-editor-add");
    let filter_id = h.rt.state.filter_editor.rows.last().expect("filter row").id;
    h.click_key(&format!("filter-value-{filter_id}"));
    h.type_text("invoice.created");
    h.click_key("filter-editor-apply");
    h.complete_page(page(&["invoice.created"], 0, 25, true));

    let header_key =
        h.rt.state
            .grid
            .column_identity_at(0)
            .expect("id header")
            .to_owned();
    let header = Harness::center(&h.find(&header_key));
    h.rt.pointer_move(header.0, header.1);
    h.rt.secondary_down(header.0, header.1);
    h.rt.secondary_up(header.0, header.1);
    h.frame(1.0 / 60.0);
    let item = h
        .elements()
        .into_iter()
        .find(|element| {
            element.label.as_deref() == Some("Sort Database Ascending")
                && element.role.starts_with("menuitem")
        })
        .expect("sort menu item mounted");
    let point = Harness::center(&item);
    h.click_point(point.0, point.1);
    assert_eq!(
        h.rt.state.browse.sort,
        Some(TableSortInput {
            column: "id".into(),
            direction: TableSortDirection::Ascending,
        })
    );
    h.complete_page(page(&["invoice.created"], 0, 25, true));

    h.rt.state.grid_has_more = true;
    h.frame(0.0);
    h.click_key("browse-page-next");
    assert_eq!(h.rt.state.browse.offset, 25);
    h.complete_page(page(
        &["invoice.created", "payment.authorized"],
        25,
        25,
        false,
    ));

    let event_column =
        h.rt.state
            .grid
            .column_identity_at(1)
            .expect("event column")
            .to_owned();
    let cell = h.cell_rect(&event_column);
    h.click_point(cell[0] + 20.0, cell[1] + cell[3] / 2.0);
    h.settle(4);
    let inspected =
        h.rt.state
            .inspector
            .as_ref()
            .expect("row inspector opened")
            .clone();
    assert_eq!(inspected.row_index, 0);
    let selected =
        h.rt.state
            .grid
            .table_state()
            .cursor()
            .map(str::to_owned)
            .expect("selected row identity");
    let filters = h.rt.state.browse.filters.clone();
    let sort = h.rt.state.browse.sort.clone();
    let orders_tab = tabs_host::active_tab_id(&h.rt.state);

    // A second tab browsing events leaves orders retained, not live.
    h.click_key("add-context-tab");
    let events_tab = tabs_host::active_tab_id(&h.rt.state);
    assert_ne!(events_tab, orders_tab);
    h.click_key("connection-profile-fixture-profile-01");
    let catalog_generation = h.rt.state.database_catalog_generation;
    complete_database_catalog_load(
        &mut h.rt.state,
        "fixture-profile-01",
        catalog_generation,
        Ok(vec!["fixture_database".into()]),
        Vec::new(),
    );
    h.invalidate();
    h.frame(0.0);
    h.settle(4);
    h.click_key("database-row-0");
    h.install_table_catalog(&["orders", "events"]);
    h.frame(0.0);
    h.settle(2);
    h.click_key("events");
    h.complete_page(page(&["customer.updated", "invoice.sent"], 0, 25, false));
    assert_eq!(h.rt.state.grid.row_count(), 2);

    // Back on orders: the retained page is reinstalled synchronously. No page
    // request is dispatched, so there is no loading gap and no generation bump.
    let generation_before_switch = h.rt.state.page_generation;
    h.click_key(&format!("context-tab-{orders_tab}"));
    assert_eq!(tabs_host::active_tab_id(&h.rt.state), orders_tab);
    assert_eq!(h.rt.state.table.as_deref(), Some("orders"));
    assert_eq!(
        h.rt.state.page_generation, generation_before_switch,
        "switching back to an unchanged tab dispatches no page request"
    );
    assert!(!h.rt.state.loading, "the retained page installs at once");
    assert!(h.rt.state.has_page);
    assert_eq!(
        h.rt.state.grid.row_count(),
        2,
        "the retained grid is already installed"
    );
    assert_eq!(h.rt.state.browse.offset, 25);
    assert_eq!(h.rt.state.browse.filters, filters);
    assert_eq!(h.rt.state.browse.sort, sort);
    assert_eq!(
        h.rt.state.browse.selected_row.as_deref(),
        Some(selected.as_str())
    );

    // The same inputs, rows and UI are restored without a reply.
    assert_eq!(h.rt.state.grid.row_count(), 2);
    assert_eq!(h.rt.state.grid.selected_row_indices(), vec![0]);
    let displayed =
        h.rt.state
            .displayed_browse_request
            .as_ref()
            .expect("completed request recorded");
    assert_eq!(displayed.input.offset, 25);
    assert_eq!(displayed.input.filters, filters);
    assert_eq!(displayed.input.sort, sort);
    assert_eq!(h.rt.state.browse.offset, 25);
    assert_eq!(h.rt.state.filter_editor.applied, filters);
    let filter_row =
        h.rt.state
            .filter_editor
            .rows
            .iter()
            .find(|row| row.column == "event")
            .expect("restored filter row");
    assert_eq!(filter_row.displayed_value(), "invoice.created");
    assert_eq!(h.rt.state.filter_value.text, "invoice.created");
    h.assert_mounted(&format!("filter-value-{}", filter_row.id), "textbox");
    assert_eq!(h.rt.state.grid.database_sort_keys().len(), 1);
    assert_eq!(h.rt.state.grid.database_sort_keys()[0].0, "id");
    assert!(matches!(
        h.rt.state.grid.database_sort_keys()[0].1,
        SortDir::Ascending
    ));
    let restored =
        h.rt.state
            .inspector
            .as_ref()
            .expect("the inspector is restored with its row");
    assert_eq!(restored.row_identity, inspected.row_identity);
    assert_eq!(restored.row_index, 0);
    assert!(h.has("row-inspector"));

    // The events tab still owns its destination and page on the way back.
    h.click_key(&format!("context-tab-{events_tab}"));
    assert_eq!(tabs_host::active_tab_id(&h.rt.state), events_tab);
    assert_eq!(h.rt.state.table.as_deref(), Some("events"));
    assert_eq!(h.rt.state.browse.offset, 0);
    assert!(h.rt.state.browse.filters.is_empty());
    assert_eq!(h.rt.state.grid.row_count(), 2);
    assert_eq!(
        h.rt.state.grid.display_cell_value(0, 1),
        Some("customer.updated")
    );

    // Direct timing of the restore path, without frame-layout noise: a
    // retained page must install synchronously.
    let started = std::time::Instant::now();
    tabs_host::select(&mut h.rt.state, &orders_tab, &mut Tx::default());
    let restore_elapsed = started.elapsed();
    assert_eq!(h.rt.state.table.as_deref(), Some("orders"));
    assert!(h.rt.state.has_page);
    assert!(
        restore_elapsed < std::time::Duration::from_millis(20),
        "a retained restore must not pay a page transfer/decode: {restore_elapsed:?}"
    );

    h.restore_handle(previous_handle);
}
