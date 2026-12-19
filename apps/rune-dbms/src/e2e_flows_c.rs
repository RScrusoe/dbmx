//! Chained UI flows covering tab retention, settings persistence, modal Escape
//! layering, filter validation, and query failure/retry. Each flow drives the
//! mounted Rune tree through Runtime pointer/key events and checks both state
//! invariants and the keys/roles that are actually on screen.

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
